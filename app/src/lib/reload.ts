// When the preview must load its page again.
import type { Preview } from "./backend";

/** Preview URL → the revision its page was last seen at. */
export type Loaded = Map<string, number>;

/** Records `p` and says whether the page shown for it is out of date. */
export function isStale(loaded: Loaded, p: Pick<Preview, "url" | "revision" | "live_reload">): boolean {
  const seen = loaded.get(p.url);
  loaded.set(p.url, p.revision);
  // First sight is a fresh load.
  return seen !== undefined && seen !== p.revision && !p.live_reload;
}
