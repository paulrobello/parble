// P4-T4 audio engine in GPU Chromium. The heaviest live audio scene the build has: a loaded track
// whose hopper releases 40 standard marbles (one every 0.2 s) onto the tray ramp, so they roll,
// pile up and clack into each other. Over 12 s the engine must start voices, record no engine,
// load or console errors, and never sound more voices than its cap. A second test feeds 64 rolling
// marbles and 64 contacts a frame through window.__parbleAudio.inject (decoded like a bridge event)
// to show the cap binds: voices are dropped or stolen, never added past it. A third injects one signal
// per mapped mechanism cue and checks each one starts a voice from a staged, decoded buffer.
// P4-T6 (C1) runs the stress track (stress2000: the allpieces run, 10 marbles) for a full 30 s run
// cycle under the master peak meter (window.__parbleAudio.meter, tapped after the limiter and before
// the mute gain), and checks no sample reaches 0 dBFS and the followed marble's roll always sounds.
import { expect, test } from "@playwright/test";

const BAD_TEXT = (t) => /%cERROR%c|\bERROR\b/.test(t) || /uncaptured|invalid|validation|panicked/i.test(t);
const MARBLES = 40;
const TRACK = {
  format: "parble",
  schema: 1,
  physics: 1,
  kit_contract: 1,
  seed: 1,
  placements: [],
  hopper: { placement: null, queue: Array(MARBLES).fill("standard"), release: { mode: "all" } },
  mechanisms: [],
  metadata: { name: "Audio stress" },
};

function watch(page) {
  const errors = [];
  const audioUrls = [];
  page.on("console", (m) => { if (m.type() === "error" || BAD_TEXT(m.text())) errors.push(m.text()); });
  page.on("pageerror", (e) => errors.push(String(e)));
  page.on("requestfailed", (r) => errors.push(`request failed: ${r.url()}`));
  page.on("request", (r) => { if (r.url().includes("/web/ui/audio/")) audioUrls.push(new URL(r.url())); });
  return { errors, audioUrls };
}

// Load the page, unlock audio with a click on the canvas and wait for every SFX file to decode.
async function unlock(page, query = "") {
  await page.goto(`/?mute=1${query}`);
  await page.waitForFunction(() => window.__parble?.ready === true, null, { timeout: 60_000 });
  expect(await page.evaluate(() => window.__parbleAudio.stats().state)).toBe("locked");
  await page.locator("canvas#parble").click({ position: { x: 20, y: 20 } });
  await page.waitForFunction(
    () => {
      const s = window.__parbleAudio.stats();
      return s.state === "running" && s.files > 0 && s.decoded + s.loadErrors === s.files;
    },
    null,
    { timeout: 30_000 },
  );
  return page.evaluate(() => window.__parbleAudio.stats());
}

test("a 40-marble run plays with no audio errors and a bounded voice count", async ({ page }) => {
  const { errors, audioUrls } = watch(page);
  const loaded = await unlock(page);
  console.log(`audio loaded: ${JSON.stringify(loaded)}`);
  expect(loaded.loadErrors).toBe(0);
  expect(loaded.decoded).toBe(loaded.files);

  // Every audio fetch carries its version-dist content hash (scripts/web/version-dist.mjs).
  const hashes = await page.evaluate(() => window.__PARBLE_HASHES);
  // The SFX files and sfx.json; the music player (music.json, one cue) is counted in music.spec.mjs.
  expect(audioUrls.filter((u) => !/\/audio\/music(\/|\.json)/.test(u.pathname)).length).toBe(loaded.files + 1);
  expect(audioUrls.filter((u) => u.searchParams.get("v") !== hashes[u.pathname.slice(1)]).map(String)).toEqual([]);

  await page.locator("#parble-import").setInputFiles({
    name: "audio-stress.parble",
    mimeType: "application/json",
    buffer: Buffer.from(JSON.stringify(TRACK)),
  });
  await page.waitForFunction(() => window.__parble?.track === "Audio stress", null, { timeout: 15_000 });

  // At least 12 s. The sim falls behind real time on a contended GPU, so wait for the last marble too.
  const samples = [];
  const start = Date.now();
  const released = () => samples.some((x) => x.marbles >= MARBLES);
  while (Date.now() - start < 12_000 || (!released() && Date.now() - start < 40_000)) {
    samples.push(
      await page.evaluate(() => {
        const s = window.__parbleAudio.stats();
        return { voices: s.activeVoices, rolls: s.rollVoices, marbles: window.__parble.marbles.length };
      }),
    );
    await page.waitForTimeout(200);
  }
  const s = await page.evaluate(() => window.__parbleAudio.stats());
  const maxVoices = Math.max(...samples.map((x) => x.voices));
  const maxRolls = Math.max(...samples.map((x) => x.rolls));
  const maxMarbles = Math.max(...samples.map((x) => x.marbles));
  console.log(`audio stress: ${JSON.stringify({ maxVoices, maxRolls, maxMarbles, stats: s })}`);

  expect(errors).toEqual([]);
  expect(s.errors, s.lastError ?? "").toBe(0);
  expect(s.loadErrors).toBe(0);
  expect(maxMarbles).toBeGreaterThanOrEqual(MARBLES);
  expect(s.contacts).toBeGreaterThan(0);
  expect(s.started).toBeGreaterThan(0);
  expect(maxRolls).toBeGreaterThan(0);
  expect(s.peakVoices).toBeLessThanOrEqual(s.cap.total);
  expect(maxVoices).toBeLessThanOrEqual(s.cap.total);
  expect(maxRolls).toBeLessThanOrEqual(s.cap.rolls);
});

test("injected 64-marble frames hit the voice cap without exceeding it", async ({ page }) => {
  const { errors } = watch(page);
  await unlock(page);
  const r = await page.evaluate(
    () =>
      new Promise((resolve) => {
        const n = 64;
        let tick = 1_000_000;
        let frames = 0;
        let max = 0;
        const step = () => {
          tick += 4;
          const sizes = ["mini", "standard", "shooter"];
          const rolls = Array.from({ length: n }, (_, i) => ({
            marble: i,
            kind: i % 3 === 0 ? "steel" : i % 3 === 1 ? "glazed" : "cats-eye",
            size: sizes[i % 3],
            speed: 0.2 + (i % 8) * 0.15,
            surface: i % 2 ? "rail" : "wood",
            contact: true,
            position: [Math.cos(i) * (0.2 + i * 0.02), 0.05, Math.sin(i) * (0.2 + i * 0.02)],
          }));
          const contacts = Array.from({ length: n }, (_, i) => ({
            marble: i,
            kind: "cats-eye",
            size: sizes[(i + 1) % 3],
            surface: i % 4 === 0 ? "marble" : "wood",
            otherKind: i % 4 === 0 ? "steel" : null,
            impulse: 0.0004 + ((i * 7 + frames) % 30) * 0.0003,
            count: 1,
            position: rolls[i].position,
          }));
          const ok = window.__parbleAudio.inject({
            type: "audioFrame",
            tick,
            contacts,
            rolls,
            mechanisms: [],
            camera: { position: [0, 0.3, 0.6], forward: [0, -0.4, -0.9], up: [0, 1, 0] },
          });
          if (!ok) return resolve({ error: "inject refused the frame" });
          max = Math.max(max, window.__parbleAudio.stats().activeVoices);
          if (++frames < 180) requestAnimationFrame(step);
          else resolve({ max, stats: window.__parbleAudio.stats() });
        };
        requestAnimationFrame(step);
      }),
  );
  console.log(`audio inject: ${JSON.stringify(r)}`);
  expect(r.error).toBeUndefined();
  const s = r.stats;
  expect(errors).toEqual([]);
  expect(s.injected).toBe(true);
  expect(s.errors, s.lastError ?? "").toBe(0);
  expect(r.max).toBeLessThanOrEqual(s.cap.total);
  expect(s.peakVoices).toBe(s.cap.total);
  expect(s.rollVoices).toBe(s.cap.rolls);
  expect(s.dropped + s.stolen).toBeGreaterThan(0);
  expect(s.rollsCulled).toBeGreaterThan(0);
});

test("every mapped mechanism signal plays its staged cue", async ({ page }) => {
  const { errors } = watch(page);
  await unlock(page);
  const signals = [
    ["mech_hopper", "release"],
    ["mech_finish", "finish"],
    ["mech_checkpoint_l1", "split"],
    ["mech_splitter_l3", "set"],
    ["mech_toggle_l3", "set"],
    ["mech_gate_oneway_l1", "open"],
    ["mech_hole_oneway_l1", "open"],
    ["mech_hole_oneway_l1", "drop"],
  ];
  const r = await page.evaluate((signals) => {
    const before = window.__parbleAudio.stats();
    const ok = window.__parbleAudio.inject({
      type: "audioFrame",
      tick: 2_000_000,
      contacts: [],
      rolls: [],
      mechanisms: signals.map(([piece, name], i) => ({
        kind: "signal",
        tick: 2_000_000,
        instance: [i, 0, 0],
        piece,
        name,
        value: 0,
      })),
      camera: { position: [0, 0.3, 0.6], forward: [0, -0.4, -0.9], up: [0, 1, 0] },
    });
    return { ok, before, after: window.__parbleAudio.stats() };
  }, signals);
  console.log(`audio mechanisms: ${JSON.stringify({ ok: r.ok, after: r.after })}`);
  expect(r.ok).toBe(true);
  expect(errors).toEqual([]);
  expect(r.after.errors, r.after.lastError ?? "").toBe(0);
  expect(r.after.started - r.before.started).toBe(signals.length);
  expect(r.after.missingBuffers - r.before.missingBuffers).toBe(0);
  expect(r.after.dropped - r.before.dropped).toBe(0);
});

// Real time on the stress track: a full 30 s run cycle plus its restart.
const STRESS_S = 32;

test("the stress track with 10 marbles never clips and never starves the followed marble", async ({ page }) => {
  test.setTimeout(180_000);
  const { errors } = watch(page);
  await unlock(page, "&scenario=stress2000");
  const started = await page.evaluate(() => window.__parbleAudio.meter());
  expect(started.running).toBe(true);
  // The sim falls behind real time on a contended GPU, so wait for the restart too.
  const samples = [];
  const start = Date.now();
  const restarted = () => samples.some((x) => x.resets > 0);
  while (Date.now() - start < STRESS_S * 1000 || (!restarted() && Date.now() - start < 90_000)) {
    samples.push(
      await page.evaluate(() => {
        const s = window.__parbleAudio.stats();
        return {
          marbles: window.__parble.marbles.length,
          followed: window.__parble.camera?.director?.followed ?? null,
          rolls: s.rollVoices,
          voices: s.activeVoices,
          resets: s.resets,
          music: s.music.state ?? null,
        };
      }),
    );
    await page.waitForTimeout(500);
  }
  const m = await page.evaluate(() => window.__parbleAudio.meter());
  const s = await page.evaluate(() => window.__parbleAudio.stats());
  const summary = {
    meter: m,
    marbles: Math.max(...samples.map((x) => x.marbles)),
    maxRolls: Math.max(...samples.map((x) => x.rolls)),
    maxVoices: Math.max(...samples.map((x) => x.voices)),
    music: [...new Set(samples.map((x) => x.music))],
    stats: s,
  };
  console.log(`audio stress2000: ${JSON.stringify(summary)}`);

  expect(errors).toEqual([]);
  expect(s.errors, s.lastError ?? "").toBe(0);
  expect(s.loadErrors).toBe(0);
  expect(summary.marbles).toBe(10);
  expect(s.resets).toBeGreaterThan(0);
  expect(s.started).toBeGreaterThan(0);
  // Gapless: every read covers the meter window, and frames came faster than that window.
  expect(m.reads).toBeGreaterThan(STRESS_S * 20);
  expect(m.maxGapMs).toBeLessThan(m.windowMs);
  expect(m.peak).toBeGreaterThan(0);
  expect(m.peak).toBeLessThan(1);
  expect(m.clippedReads).toBe(0);
  expect(m.focusFrames).toBeGreaterThan(0);
  expect(m.focusSilent).toBe(0);
  expect(s.peakVoices).toBeLessThanOrEqual(s.cap.total);
});
