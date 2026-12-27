// What Settings → GitHub shows, from the repository agent.yaml names, the
// project's github.com `origin` remote and the person's own connection.
// Pure, so it is unit-tested (tests/githubState.test.ts).

export type GithubView =
  /** Not in agent.yaml; `origin` can be connected. */
  | { kind: "offer"; repository: string }
  /** Not in agent.yaml, and there is no github.com remote to offer. */
  | { kind: "noRemote" }
  /** In agent.yaml. `other`: the origin remote, when it is another repository. */
  | { kind: "declared"; repository: string; connected: boolean; other: string | null };

export function githubView(
  declared: string | null,
  origin: string | null,
  status: { repository: string; connected: boolean; stored: boolean } | null,
): GithubView {
  if (!declared) return origin ? { kind: "offer", repository: origin } : { kind: "noRemote" };
  // GitHub names ignore case.
  const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
  return {
    kind: "declared",
    repository: declared,
    connected: !!status && same(status.repository, declared) && status.connected && status.stored,
    other: origin && !same(origin, declared) ? origin : null,
  };
}
