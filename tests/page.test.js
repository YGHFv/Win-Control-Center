import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";
import { createLatestWriter, createRevision, enabledQueries } from "../src/lib/state.js";

const page = readFileSync(new URL("../src/routes/+page.svelte", import.meta.url), "utf8");
const script = page.match(/<script>([\s\S]*?)<\/script>/)?.[1].replace(/^\s*import .*$/gm, "");
assert.ok(script);

/** @param {(command: string, args?: any) => Promise<any>} invoke */
function context(invoke) {
  return vm.createContext({
    console, Date, Map, setTimeout, clearTimeout,
    onMount: () => {}, tick: async () => {}, invoke,
    document: {querySelector: () => null},
    createLatestWriter, createRevision, enabledQueries,
  });
}

test("actual page discards a stale poll after the user finishes a volume change", async () => {
  /** @type {Record<string, (value: any) => void>} */
  const replies = {};
  const ctx = context((command) => new Promise((resolve) => { replies[command] = resolve; }));
  vm.runInContext(script, ctx);
  vm.runInContext("panelActive = true; initialLoaded = true; sysVol = 30;", ctx);
  const pending = vm.runInContext("loadState(true)", ctx);
  vm.runInContext("sysVol = 80; handleDragStart(); handleDragEnd();", ctx);
  replies.get_system_volume([0.3, false]);
  replies.get_mic_volume([0.4, false]);
  replies.get_mouse_speed(10);
  replies.get_app_volumes([]);
  await pending;
  assert.equal(vm.runInContext("sysVol", ctx), 80);
  assert.equal(vm.runInContext("pollingLock", ctx), false);
});

test("actual page does not poll a hidden panel or disabled controls", async () => {
  /** @type {string[]} */
  const calls = [];
  const ctx = context(async (command) => { calls.push(command); return []; });
  vm.runInContext(script, ctx);
  await vm.runInContext("Promise.all([loadState(true), loadMonitors(true)])", ctx);
  assert.deepEqual(calls, []);
  vm.runInContext("panelActive = true; for (const key in panelVisibility) panelVisibility[key] = false;", ctx);
  await vm.runInContext("Promise.all([loadState(true), loadMonitors(true)])", ctx);
  assert.deepEqual(calls, []);
});

test("actual page reports endpoint failure while applying successful controls", async () => {
  const ctx = context(async (command) => {
    if (command === "get_system_volume") throw Error("endpoint disconnected");
    if (command === "get_mic_volume") return [0.45, false];
    if (command === "get_mouse_speed") return 12;
    return [];
  });
  vm.runInContext(script, ctx);
  vm.runInContext("panelActive = true", ctx);
  await vm.runInContext("loadState(true)", ctx);
  assert.match(vm.runInContext("controlErrors.speaker", ctx), /endpoint disconnected/);
  assert.equal(vm.runInContext("micVol", ctx), 45);
  assert.equal(vm.runInContext("mouseSpeed", ctx), 12);
});

test("shortcut starts disabled and saving a combination does not enable it", async () => {
  /** @type {any[]} */
  const writes = [];
  const ctx = context(async (command, args) => {
    assert.equal(command, "set_shortcut");
    writes.push(args.settings);
    return { ...args.settings, error: null };
  });
  vm.runInContext(script, ctx);
  assert.equal(vm.runInContext("trayMenuState.shortcut.enabled", ctx), false);
  assert.equal(vm.runInContext("trayMenuState.shortcut.combination", ctx), "Ctrl+X");
  vm.runInContext("shortcutModifiers = 'Ctrl+Alt'; shortcutKey = 'X'", ctx);
  await vm.runInContext("saveShortcut(trayMenuState.shortcut.enabled)", ctx);
  assert.equal(writes[0].enabled, false);
  assert.equal(writes[0].combination, "Ctrl+Alt+X");
  await vm.runInContext("saveShortcut(true)", ctx);
  assert.equal(vm.runInContext("trayMenuState.shortcut.enabled", ctx), true);
  await vm.runInContext("saveShortcut(false)", ctx);
  assert.equal(vm.runInContext("trayMenuState.shortcut.enabled", ctx), false);
});

test("failed shortcut registration keeps the checkbox disabled and shows an error", async () => {
  const ctx = context(async () => { throw Error("shortcut occupied"); });
  vm.runInContext(script, ctx);
  await vm.runInContext("saveShortcut(true)", ctx);
  assert.equal(vm.runInContext("trayMenuState.shortcut.enabled", ctx), false);
  assert.match(vm.runInContext("menuError", ctx), /occupied/);
  assert.equal(vm.runInContext("menuBusy", ctx), false);
});
