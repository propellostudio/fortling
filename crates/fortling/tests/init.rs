//! M0 acceptance: `fortling init` in a sample Next.js repo produces a valid file.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fortling(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fortling"))
        .args(args)
        .current_dir(cwd)
        // Not the developer's own sign-in and settings.
        .env("FORTLING_STATE_DIR", cwd.join("no-state"))
        .output()
        .unwrap()
}

fn copy_fixture(name: &str) -> tempfile::TempDir {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata")
        .join(name);
    let dst = tempfile::tempdir().unwrap();
    copy_dir(&src, dst.path());
    dst
}

fn copy_dir(src: &Path, dst: &Path) {
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&to).unwrap();
            copy_dir(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

fn ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn init_nextjs_produces_schema_valid_spec() {
    let repo = copy_fixture("nextjs-sample");
    let stdout = ok(&fortling(&["init"], repo.path()));
    assert!(stdout.contains("detected: Node, Next.js"), "{stdout}");

    let text = std::fs::read_to_string(repo.path().join("agent.yaml")).unwrap();

    // 1. Validates against the published schema file on disk, independently of
    //    the CLI's own validation path.
    let schema_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../schema/agent.schema.json");
    let schema: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(schema_path).unwrap()).unwrap();
    let doc = fortling_spec::load::parse(&text).unwrap();
    let errors: Vec<String> = jsonschema::validator_for(&schema)
        .unwrap()
        .iter_errors(&doc)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:?}\n{text}");

    // 2. The CLI agrees, from a subdirectory (spec discovery walks up).
    let out = ok(&fortling(&["validate"], &repo.path().join("app")));
    assert!(out.contains("valid"), "{out}");

    // 3. Content is what a Next.js repo needs.
    let (_, spec, _) = fortling_spec::resolve(&text, None).unwrap();
    assert_eq!(spec.runtime.image, "base/node-24");
    assert!(
        spec.network
            .egress
            .allow
            .contains(&"registry.npmjs.org".into())
    );
    assert!(
        text.contains("from: keychain://"),
        "secret must be a reference"
    );
}

#[test]
fn init_refuses_to_overwrite_without_force() {
    let repo = copy_fixture("nextjs-sample");
    ok(&fortling(&["init"], repo.path()));
    let again = fortling(&["init"], repo.path());
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));
    ok(&fortling(
        &["init", "--force", "--agent", "codex"],
        repo.path(),
    ));
    let text = std::fs::read_to_string(repo.path().join("agent.yaml")).unwrap();
    assert!(text.contains("command: [\"codex\"]"));
}

#[test]
fn init_takes_a_preset_an_image_and_hosts() {
    let repo = copy_fixture("nextjs-sample");
    let text = ok(&fortling(
        &[
            "init",
            "--print",
            "--preset",
            "strict",
            "--image",
            "base/go-1.25",
            "--allow",
            "github.com,*.example.com",
            "--allow",
            "registry.npmjs.org",
        ],
        repo.path(),
    ));
    let (resolved, spec, _) = fortling_spec::resolve(&text, None).unwrap();
    assert_eq!(resolved.preset, "strict");
    assert_eq!(spec.runtime.image, "base/go-1.25");
    // The detected registry stays; naming it again changes nothing.
    assert_eq!(
        spec.network.egress.allow,
        ["registry.npmjs.org", "github.com", "*.example.com"]
    );

    let bad = fortling(&["init", "--allow", "https://github.com"], repo.path());
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("not a host name"));
    assert!(
        !fortling(&["init", "--preset", "lax"], repo.path())
            .status
            .success()
    );
    assert!(!repo.path().join("agent.yaml").exists());
}

#[test]
fn resolve_shows_layers_and_profiles() {
    let repo = copy_fixture("nextjs-sample");
    std::fs::write(
        repo.path().join("agent.yaml"),
        "version: 1\nnetwork: { egress: { allow: [api.anthropic.com, registry.npmjs.org] } }\n\
         profiles:\n  ci: { network: { egress: { allow: [registry.npmjs.org] } } }\n  \
         more: { network: { egress: { allow+: [github.com] } } }\n",
    )
    .unwrap();

    let table = ok(&fortling(&["resolve"], repo.path()));
    assert!(table.contains("/runtime/isolation"), "{table}");
    assert!(table.contains("[preset:standard]"), "{table}");
    assert!(table.contains("[file replace]"), "{table}");

    let ci = ok(&fortling(
        &["resolve", "--profile", "ci", "--format", "json"],
        repo.path(),
    ));
    let v: serde_json::Value = serde_json::from_str(&ci).unwrap();
    assert_eq!(
        v["value"]["network"]["egress"]["allow"],
        serde_json::json!(["registry.npmjs.org"])
    );

    let more = ok(&fortling(&["resolve", "-p", "more"], repo.path()));
    assert!(
        more.contains("file replace → profile:more append"),
        "{more}"
    );

    let bad = fortling(&["validate", "-p", "nope"], repo.path());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown profile 'nope'"));
}

#[test]
fn validate_reports_schema_errors_with_paths() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join("agent.yaml"),
        "version: 1\nnetwork: { egress: { default: maybe } }\n",
    )
    .unwrap();
    let out = fortling(&["validate"], repo.path());
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("/network/egress/default"), "{err}");
}
