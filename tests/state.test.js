import { test } from "node:test";
import assert from "node:assert/strict";
import { createLatestWriter, createRevision, enabledQueries } from "../src/lib/state.js";

const wait = (ms = 15) => new Promise((resolve) => setTimeout(resolve, ms));

test("separate applications retain their final volume writes", async () => {
  /** @type {any[]} */
  const calls = [];
  const writer = createLatestWriter(async (id, v) => { calls.push([id, v]); }, () => {}, 1);
  writer.set("a", 20);
  writer.set("b", 80);
  await wait();
  assert.deepEqual(calls, [["a", 20], ["b", 80]]);
  assert.equal(writer.busy(), false);
});

test("a slow hardware write only keeps the newest queued value", async () => {
  /** @type {number[]} */
  const calls = [];
  let release = () => {};
  const blocked = new Promise((resolve) => { release = () => resolve(undefined); });
  const writer = createLatestWriter(async (id, v) => {
    calls.push(v);
    if (v === 10) await blocked;
  }, () => {}, 1);
  writer.set("a", 10);
  await wait();
  writer.set("a", 20);
  writer.set("a", 30);
  release();
  await wait();
  assert.deepEqual(calls, [10, 30]);
});

test("errors are delivered and do not block subsequent writes", async () => {
  /** @type {any[]} */
  const results = [];
  const writer = createLatestWriter(async (_, v) => { if (v === 1) throw new Error("offline"); }, (_, e) => results.push(e), 1);
  writer.set("a", 1);
  await wait();
  writer.set("a", 2);
  await wait();
  assert.equal(results[0].message, "offline");
  assert.equal(results[1], null);
});

test("disposing cancels pending writes", async () => {
  let calls = 0;
  const writer = createLatestWriter(async () => { calls++; }, () => {}, 1);
  writer.set("a", 1);
  writer.dispose();
  await wait();
  assert.equal(calls, 0);
});

test("old poll snapshot is invalid after a completed interaction", () => {
  const revision = createRevision();
  const beforeRequest = revision.snapshot();
  revision.bump();
  revision.bump();
  assert.equal(revision.current(beforeRequest), false);
  assert.equal(revision.current(revision.snapshot()), true);
});

test("disabled controls do not issue audio or mouse requests", () => {
  const controls = {speaker:false, microphone:false, mouse_speed:false, volume_mixer:false, brightness:false};
  assert.deepEqual(enabledQueries(controls), []);
  controls.speaker = true;
  assert.deepEqual(enabledQueries(controls), [["speaker", "get_system_volume"]]);
});
