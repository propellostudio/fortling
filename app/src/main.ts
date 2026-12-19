import { report } from "./boot";
import { mount } from "svelte";
import App from "./App.svelte";
import "./app.css";

let app: ReturnType<typeof mount> | undefined;
try {
  app = mount(App, { target: document.getElementById("app")! });
  report("UI mounted");
} catch (e) {
  report(`mount failed: ${(e as Error)?.stack ?? String(e)}`);
  throw e;
}

// Freeze Object.prototype once our own code has loaded, against prototype
// pollution from anything processed at runtime. Not via Tauri's
// `freezePrototype`, which freezes it before any script runs: xterm.js assigns
// `toString` on a plain object while loading, which then throws and leaves the
// window blank (D45).
Object.freeze(Object.prototype);

export default app;
