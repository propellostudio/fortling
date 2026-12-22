//! D66 against Docker: both ways Start makes the helper image work in a real
//! engine. The source build (development fortling) runs
//! `images/proxy/Dockerfile` through the API's classic builder; its static
//! binaries are then fed to the release path (`FROM scratch` + binaries), and
//! both images run them. Throwaway tags; the shared image is not touched.
//!
//! Needs a Docker engine with internet access (Rust image, crates).
//! `FORTLING_REQUIRE_DOCKER=1` turns a skip into a failure.

mod common;

use std::process::Command;

use common::*;
use fortling::helpers::{Arch, HelperImage};
use fortling_driver::SandboxDriver;
use fortling_driver_docker::DockerDriver;

fn docker(args: &[&str]) -> std::process::Output {
    Command::new("docker").args(args).output().unwrap()
}

/// The relay with no arguments prints its usage: it executes in the image.
fn assert_runs(tag: &str) {
    let out = docker(&[
        "run",
        "--rm",
        "--network",
        "none",
        "--entrypoint",
        "/fortling-relay",
        tag,
    ]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("usage: fortling-relay"), "{tag}: {err}");
    let user = docker(&["image", "inspect", "--format", "{{.Config.User}}", tag]);
    assert_eq!(String::from_utf8_lossy(&user.stdout).trim(), "65532:65532");
    let files = docker(&[
        "create",
        "--name",
        &format!("{}-probe", tag.replace([':', '.'], "-")),
        tag,
    ]);
    assert!(files.status.success());
    let probe = format!("{}-probe", tag.replace([':', '.'], "-"));
    // No shell, no OS: only the two binaries (and what Docker adds itself).
    let export = Command::new("sh")
        .args(["-c", &format!("docker export {probe} | tar -t")])
        .output()
        .unwrap();
    docker(&["rm", &probe]);
    let listing = String::from_utf8_lossy(&export.stdout);
    assert!(listing.lines().any(|l| l == "fortling-proxy"), "{listing}");
    assert!(
        !listing
            .lines()
            .any(|l| l.starts_with("bin/") || l.starts_with("usr/")),
        "{listing}"
    );
}

#[test]
fn source_build_and_release_binaries_make_working_scratch_images() {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED helper image suite: no Docker engine ({e})");
        return;
    }
    let pid = std::process::id();
    let source_tag = format!("fortling-proxy:test-source-{pid}");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let d = DockerDriver::connect().unwrap();
    let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    let mut req = HelperImage::from_checkout(checkout).request(None).unwrap();
    req.tag = source_tag.clone();
    assert!(rt.block_on(d.build_image(&req)).unwrap(), "built");
    assert!(rt.block_on(d.has_image(&source_tag)).unwrap());
    assert_runs(&source_tag);

    // The release path, with the binaries just built.
    let tmp = tempfile::tempdir().unwrap();
    let probe = format!("fortling-helper-extract-{pid}");
    assert!(
        docker(&["create", "--name", &probe, &source_tag])
            .status
            .success()
    );
    for b in ["fortling-proxy", "fortling-relay"] {
        let dest = tmp.path().join(b);
        assert!(
            docker(&["cp", &format!("{probe}:/{b}"), dest.to_str().unwrap()])
                .status
                .success()
        );
    }
    docker(&["rm", &probe]);
    let arch = rt
        .block_on(d.capabilities())
        .unwrap()
        .arch
        .expect("engine arch");
    let set: &'static [Arch] = Box::leak(Box::new([Arch {
        arch: Box::leak(arch.clone().into_boxed_str()),
        proxy: Box::leak(
            std::fs::read(tmp.path().join("fortling-proxy"))
                .unwrap()
                .into_boxed_slice(),
        ),
        relay: Box::leak(
            std::fs::read(tmp.path().join("fortling-relay"))
                .unwrap()
                .into_boxed_slice(),
        ),
    }]));
    let release = HelperImage::from_binaries(set);
    let mut req = release.request(Some(&arch)).unwrap();
    let release_tag = format!("fortling-proxy:test-release-{pid}");
    req.tag = release_tag.clone();
    assert!(rt.block_on(d.build_image(&req)).unwrap(), "built");
    assert_runs(&release_tag);

    docker(&["rmi", &source_tag, &release_tag]);
}
