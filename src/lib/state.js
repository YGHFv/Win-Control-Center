/** Serialize writes per control, keeping the latest pending value. Different
 * controls have independent timers and cannot cancel each other's final value.
 * @param {(key: string, value: any) => Promise<unknown>} write
 * @param {(key: string, error: unknown | null) => void} settled
 * @param {number} delay
 */
export function createLatestWriter(write, settled, delay = 50) {
  /** @type {Map<string, {value: any, pending: boolean, running: boolean, timer: ReturnType<typeof setTimeout> | undefined}>} */
  const entries = new Map();
  let disposed = false;
  /** @param {string} key */
  async function flush(key) {
    const entry = entries.get(key);
    if (!entry || entry.running || disposed) return;
    entry.timer = undefined;
    entry.running = true;
    try {
      while (entry.pending && !disposed) {
        const value = entry.value;
        entry.pending = false;
        try {
          await write(key, value);
          if (!disposed) settled(key, null);
        } catch (error) {
          if (!disposed) settled(key, error);
        }
      }
    } finally {
      entries.delete(key);
    }
  }
  return {
    /** @param {string} key @param {any} value */
    set(key, value) {
      if (disposed) return;
      let entry = entries.get(key);
      if (!entry) {
        entry = { value, pending: true, running: false, timer: undefined };
        entries.set(key, entry);
      }
      entry.value = value;
      entry.pending = true;
      if (!entry.running) {
        clearTimeout(entry.timer);
        entry.timer = setTimeout(() => void flush(key), delay);
      }
    },
    busy() { return entries.size > 0; },
    dispose() {
      disposed = true;
      for (const entry of entries.values()) clearTimeout(entry.timer);
      entries.clear();
    },
  };
}

/** A monotonic revision also catches multiple interactions in one millisecond. */
export function createRevision() {
  let version = 0;
  return {
    bump() { version += 1; },
    snapshot() { return version; },
    /** @param {number} previous */
    current(previous) { return previous === version; },
  };
}

/** @param {{speaker:boolean,microphone:boolean,mouse_speed:boolean,volume_mixer:boolean,brightness:boolean}} controls */
export function enabledQueries(controls) {
  return [
    ["speaker", "get_system_volume"],
    ["microphone", "get_mic_volume"],
    ["mouse_speed", "get_mouse_speed"],
    ["volume_mixer", "get_app_volumes"],
  ].filter(([key]) => controls[/** @type {keyof typeof controls} */ (key)]);
}
