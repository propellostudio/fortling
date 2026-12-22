// The settings form (M7), generated from agent.yaml's JSON Schema: a tree of
// fields for one scope (the base file, or one profile), each holding the
// file's own value as text. Pure functions, no Svelte: tested with
// `node --test` (settingsForm.test.ts).
//
// A field the file does not set is "unset": it follows the earlier layers
// (preset, built-in defaults), and the form shows what they resolve to. Setting
// it writes it into agent.yaml; "use preset" removes it again.

export type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
type Schema = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

export type Kind = "group" | "dict" | "enum" | "bool" | "number" | "string" | "list" | "map" | "ports" | "json";

export interface Field {
  /** Path in agent.yaml, e.g. ["profiles", "ci", "runtime", "isolation"]. */
  path: string[];
  /** Path joined, unique per field. */
  key: string;
  /** JSON Pointer of the same field in the resolved spec (no `profiles/x`, no `+`). */
  ptr: string;
  label: string;
  description?: string;
  kind: Kind;
  options?: string[];
  examples?: string[];
  pattern?: string;
  /** For `list`: items are numbers. */
  numeric?: boolean;
  children?: Field[];
  /** A `dict` entry (one secret, one profile) that can be removed whole. */
  removable?: boolean;
  /** The file's own value at `path`, if it sets one. */
  value?: Json;
}

export interface Draft {
  text: string;
  /** Not set in agent.yaml: follows earlier layers. */
  unset: boolean;
}

export interface FieldChange {
  path: string[];
  value?: Json;
}

const SEP = "\u0000";
export const keyOf = (path: string[]) => path.join(SEP);

function deref(schema: Schema, node: Schema | undefined): Schema {
  let n = node ?? {};
  for (let i = 0; i < 16 && typeof n.$ref === "string"; i++) {
    const name = n.$ref.replace("#/$defs/", "");
    n = { ...schema.$defs?.[name], description: n.description ?? schema.$defs?.[name]?.description };
  }
  return n;
}

function get(v: Json | undefined, k: string): Json | undefined {
  return v && typeof v === "object" && !Array.isArray(v) ? v[k] : undefined;
}

function isScalarItems(schema: Schema, items: Schema | undefined): "string" | "number" | null {
  const it = deref(schema, items);
  if (it.type === "string") return "string";
  if (it.type === "integer" || it.type === "number") return "number";
  return null;
}

const escapePtr = (k: string) => k.replaceAll("~", "~0").replaceAll("/", "~1");

/**
 * The fields of one scope. `scope` is null for the base file, or a profile
 * name. `extra` lists names added in the form but not yet in the file, per
 * dict key (e.g. a new secret).
 */
export function buildFields(
  schema: Schema,
  file: Json,
  scope: string | null,
  extra: Record<string, string[]> = {},
): Field[] {
  const root = scope === null ? schema : deref(schema, schema.$defs.profile);
  const prefix = scope === null ? [] : ["profiles", scope];
  const value = scope === null ? file : get(get(file, "profiles"), scope);
  return children(schema, root, prefix, [], value, extra).filter(
    (f) => !(scope === null && (f.label === "version" || f.label === "profiles")),
  );
}

function children(
  schema: Schema,
  node: Schema,
  path: string[],
  rel: string[],
  value: Json | undefined,
  extra: Record<string, string[]>,
): Field[] {
  const out: Field[] = [];
  for (const [k, sub] of Object.entries(node.properties ?? {})) {
    const v = get(value, k);
    // `allow+` style keys: shown only where the file already uses them.
    if (k.endsWith("+") && v === undefined) continue;
    out.push(build(schema, sub as Schema, [...path, k], [...rel, k], v, extra));
  }
  return out;
}

function build(
  schema: Schema,
  raw: Schema,
  path: string[],
  rel: string[],
  value: Json | undefined,
  extra: Record<string, string[]>,
): Field {
  const node = deref(schema, raw);
  const label = path[path.length - 1];
  const ptr = "/" + rel.map((k) => escapePtr(k.replace(/\+$/, ""))).join("/");
  const base = {
    path,
    key: keyOf(path),
    ptr,
    label: label.endsWith("+") ? `${label} (adds to earlier layers)` : label,
    description: node.description as string | undefined,
    value,
  };
  if (Array.isArray(node.enum)) {
    return { ...base, kind: "enum", options: node.enum.map(String) };
  }
  if (node.oneOf) {
    // preview.ports: "auto" or a list of ports (objects only by hand).
    const simple =
      value === undefined ||
      value === "auto" ||
      (Array.isArray(value) && value.every((x) => typeof x === "number"));
    return { ...base, kind: label === "ports" && simple ? "ports" : "json" };
  }
  if (node.type === "object" || node.properties || node.additionalProperties) {
    if (node.properties) {
      return { ...base, kind: "group", children: children(schema, node, path, rel, value, extra) };
    }
    const addl = deref(schema, node.additionalProperties);
    if (addl.type === "string") return { ...base, kind: "map" };
    if (addl.type === "object" || addl.properties) {
      const names = new Set<string>([
        ...Object.keys(value && typeof value === "object" && !Array.isArray(value) ? value : {}),
        ...(extra[keyOf(path)] ?? []),
      ]);
      const entries = [...names].map((n) => ({
        ...build(schema, addl, [...path, n], [...rel, n], get(value, n), extra),
        removable: true,
      }));
      return { ...base, kind: "dict", children: entries };
    }
    return { ...base, kind: "json" };
  }
  if (node.type === "array") {
    const items = isScalarItems(schema, node.items);
    if (items) {
      const it = deref(schema, node.items);
      return { ...base, kind: "list", numeric: items === "number", pattern: it.pattern };
    }
    return { ...base, kind: "json" };
  }
  if (node.type === "boolean") return { ...base, kind: "bool" };
  if (node.type === "integer" || node.type === "number") return { ...base, kind: "number" };
  if (node.type === "string") {
    return { ...base, kind: "string", pattern: node.pattern, examples: node.examples };
  }
  return { ...base, kind: "json" };
}

/** The leaves (editable fields) under `fields`, depth first. */
export function leaves(fields: Field[]): Field[] {
  return fields.flatMap((f) => (f.children ? leaves(f.children) : [f]));
}

/** A value as the text its field edits. */
export function toText(f: Field, v: Json | undefined): string {
  if (v === undefined || v === null) return "";
  switch (f.kind) {
    case "list":
      return Array.isArray(v) ? v.map(String).join("\n") : JSON.stringify(v);
    case "ports":
      return Array.isArray(v) ? v.join(", ") : String(v);
    case "map":
      return typeof v === "object" && !Array.isArray(v)
        ? Object.entries(v)
            .map(([k, x]) => `${k}=${typeof x === "string" ? x : JSON.stringify(x)}`)
            .join("\n")
        : JSON.stringify(v);
    case "json":
      return JSON.stringify(v);
    default:
      return String(v);
  }
}

export function initialDraft(f: Field): Draft {
  return { text: toText(f, f.value), unset: f.value === undefined };
}

/** The value a field's text stands for, or an error to show beside it. */
export function parse(f: Field, text: string): { value: Json } | { error: string } {
  const t = text.trim();
  switch (f.kind) {
    case "bool":
      return t === "true" || t === "false" ? { value: t === "true" } : { error: "true or false" };
    case "number": {
      const n = Number(t);
      return t !== "" && Number.isFinite(n) ? { value: n } : { error: "a number" };
    }
    case "enum":
      return f.options?.includes(t) ? { value: t } : { error: `one of ${f.options?.join(", ")}` };
    case "string":
      if (f.pattern && !new RegExp(f.pattern, "u").test(t)) return { error: `does not match ${f.pattern}` };
      return { value: t };
    case "list": {
      const items = text
        .split("\n")
        .map((l) => l.trim())
        .filter((l) => l !== "");
      if (f.numeric) {
        const nums = items.map(Number);
        return nums.every(Number.isInteger) ? { value: nums } : { error: "whole numbers, one per line" };
      }
      if (f.pattern) {
        const re = new RegExp(f.pattern, "u");
        const bad = items.find((i) => !re.test(i));
        if (bad !== undefined) return { error: `"${bad}" is not valid here` };
      }
      return { value: items };
    }
    case "ports": {
      if (t === "auto") return { value: "auto" };
      const nums = t
        .split(/[\s,]+/)
        .filter((x) => x !== "")
        .map(Number);
      return nums.every((n) => Number.isInteger(n) && n >= 1 && n <= 65535)
        ? { value: nums }
        : { error: '"auto", or ports separated by commas' };
    }
    case "map": {
      const out: Record<string, string> = {};
      for (const line of text.split("\n")) {
        if (line.trim() === "") continue;
        const i = line.indexOf("=");
        if (i <= 0) return { error: `"${line.trim()}": use NAME=value, one per line` };
        out[line.slice(0, i).trim()] = line.slice(i + 1);
      }
      return { value: out };
    }
    default:
      try {
        return { value: JSON.parse(t) as Json };
      } catch {
        return { error: "JSON" };
      }
  }
}

/**
 * The changes to send for the drafts that differ from the file, plus removed
 * dict entries (whose own fields are then skipped). Errors are per field key.
 */
export function collectChanges(
  fields: Field[],
  drafts: Record<string, Draft>,
  removed: Set<string>,
): { changes: FieldChange[]; errors: Record<string, string> } {
  const changes: FieldChange[] = [];
  const errors: Record<string, string> = {};
  const walk = (fs: Field[]) => {
    for (const f of fs) {
      if (removed.has(f.key)) {
        if (f.value !== undefined) changes.push({ path: f.path, value: null });
        continue;
      }
      if (f.children) {
        walk(f.children);
        continue;
      }
      const d = drafts[f.key];
      if (!d) continue;
      const init = initialDraft(f);
      if (d.unset) {
        if (!init.unset) changes.push({ path: f.path, value: null });
        continue;
      }
      if (!init.unset && d.text === init.text) continue;
      const r = parse(f, d.text);
      if ("error" in r) {
        errors[f.key] = r.error;
        continue;
      }
      if (JSON.stringify(r.value) !== JSON.stringify(f.value)) changes.push({ path: f.path, value: r.value });
    }
  };
  walk(fields);
  return { changes, errors };
}

/** A secret the user's agent sign-in adds (M5.5): in the resolved spec, never in agent.yaml. */
export interface SignInSecret {
  name: string;
  from: string;
  hosts: string[];
}

/**
 * The secrets in a resolved spec that come from the user's sign-in layer, for
 * a read-only row in the Secrets section: editing them there would write the
 * user's credential reference into the repo's agent.yaml.
 */
export function signInSecrets(
  resolved: { value: Record<string, unknown>; origins: Record<string, { layer: { kind: string } }> } | null,
): SignInSecret[] {
  const secrets = resolved?.value?.secrets;
  if (!secrets || typeof secrets !== "object" || Array.isArray(secrets)) return [];
  return Object.entries(secrets as Record<string, unknown>)
    .filter(([name]) => resolved!.origins[`/secrets/${name.replaceAll("~", "~0").replaceAll("/", "~1")}/from`]?.layer.kind === "user")
    .map(([name, s]) => {
      const o = (s && typeof s === "object" ? s : {}) as Record<string, unknown>;
      return {
        name,
        from: typeof o.from === "string" ? o.from : "",
        hosts: Array.isArray(o.hosts) ? o.hosts.filter((h): h is string => typeof h === "string") : [],
      };
    });
}
