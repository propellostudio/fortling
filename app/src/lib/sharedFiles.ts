// The list of the user's files shared with the agent (Settings → Your files),
// as edits on plain data. The daemon decides what each entry would share.
import type { EntryReport, SharedFile, SharedKind } from "./backend";

/** The entries of a report, without what the daemon found in them. */
export function entriesOf(report: { entries: EntryReport[] }): SharedFile[] {
  return report.entries.map(({ path, kind, include }) => ({ path, kind, ...(include?.length ? { include } : {}) }));
}

/** Add the paths that are not listed yet. */
export function addPaths(files: SharedFile[], paths: string[], kind: SharedKind): SharedFile[] {
  const listed = new Set(files.map((f) => f.path));
  const added = [...new Set(paths.map((p) => p.trim()).filter((p) => p !== "" && !listed.has(p)))];
  return [...files, ...added.map((path) => ({ path, kind }))];
}

export function removeEntry(files: SharedFile[], at: number): SharedFile[] {
  return files.filter((_, i) => i !== at);
}

/** Move an entry up (-1) or down (1); instructions are combined in list order. */
export function moveEntry(files: SharedFile[], at: number, by: -1 | 1): SharedFile[] {
  const to = at + by;
  if (to < 0 || to >= files.length) return files;
  const next = [...files];
  [next[at], next[to]] = [next[to], next[at]];
  return next;
}

/** Share a file that looks secret anyway, or stop doing so. */
export function setIncluded(files: SharedFile[], at: number, file: string, on: boolean): SharedFile[] {
  return files.map((f, i) => {
    if (i !== at) return f;
    const include = new Set(f.include ?? []);
    if (on) include.add(file);
    else include.delete(file);
    return { path: f.path, kind: f.kind, ...(include.size ? { include: [...include].sort() } : {}) };
  });
}

/** The files of an entry that would be shared. Folder rows are not files. */
export function sharedNames(entry: EntryReport): string[] {
  return entry.files.filter((f) => f.shared && f.path !== "" && !f.path.endsWith("/")).map((f) => f.path);
}
