// The web player's AAC stream (SKADI-T-0812): a file whose audio the browser
// cannot play goes to the server's HLS stream (SKADI-T-0811), one it can play
// stays on `…/video`. The API is answered in the browser: the film, the
// playlist, its segments and the end. Segments are real media made here with
// ffmpeg; where ffmpeg is missing the playback checks print SKIPPED and the
// choice, track and leave checks still run.
import { test, expect, type Page } from "@playwright/test";
import { execFileSync } from "child_process";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";

const FFMPEG = process.env.SKADI_TEST_FFMPEG || "ffmpeg";
const SEG_SECS = 4;
const SEGMENTS = 3;

type Media = { segs: Buffer[]; mp4: Buffer };
let media: Media | null = null;

function haveFfmpeg(): boolean {
  try {
    execFileSync(FFMPEG, ["-version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
}

/** A 12 s clip: H.264 with a keyframe every 2 s and AAC, as three 4 s
 * MPEG-TS segments (what the server sends) and as an MP4 (the file). */
function makeMedia(): Media | null {
  if (!haveFfmpeg()) return null;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "skadi-stream-"));
  const common = [
    "-hide_banner", "-loglevel", "error", "-y",
    "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
    "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
    "-t", String(SEG_SECS * SEGMENTS),
    "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p",
    "-g", "48", "-keyint_min", "48", "-sc_threshold", "0",
    "-c:a", "aac", "-ac", "2",
  ];
  try {
    execFileSync(FFMPEG, [
      ...common,
      "-muxdelay", "0", "-muxpreload", "0",
      "-f", "segment", "-segment_time", String(SEG_SECS), "-segment_format", "mpegts",
      path.join(dir, "seg_%d.ts"),
    ]);
    execFileSync(FFMPEG, [...common, "-movflags", "+faststart", path.join(dir, "film.mp4")]);
  } catch (e) {
    console.log(`SKIPPED stream playback checks: ffmpeg could not make the clip (${e})`);
    return null;
  }
  const segs = [...Array(SEGMENTS).keys()].map((i) => fs.readFileSync(path.join(dir, `seg_${i}.ts`)));
  const mp4 = fs.readFileSync(path.join(dir, "film.mp4"));
  fs.rmSync(dir, { recursive: true, force: true });
  return { segs, mp4 };
}

test.beforeAll(() => {
  media = makeMedia();
  if (!media) console.log(`SKIPPED stream playback checks: no working ffmpeg (${FFMPEG})`);
});

/** The film the watch page reads, its one edition imported with `codecs`. */
function film(codecs: string[], secs = SEG_SECS * SEGMENTS) {
  return {
    id: "m1",
    title: "Stream Test",
    monitored: true,
    editions: [
      {
        id: "e1",
        kind: "k1",
        status: { Imported: {} },
        media_info: {
          container: "mkv",
          video: { codec: "h264", width: 320, height: 180 },
          audio_tracks: codecs.map((c) => ({ codec: c, channels: 6 })),
          duration_secs: secs,
        },
      },
    ],
  };
}

type Seen = { playlists: URL[]; segments: number[]; ends: string[]; files: number };

/** Answer the film's API in the browser and note what the player asks. */
type Listed = { codec: string; channels: number; title?: string; language?: string; default?: boolean }[];

async function mockFilm(
  page: Page,
  codecs: string[],
  segments = SEGMENTS,
  listed: Listed | null = null,
): Promise<Seen> {
  const seen: Seen = { playlists: [], segments: [], ends: [], files: 0 };
  // `…/audio-tracks` (SKADI-T-0811): the file's own list, or absent (an
  // older server), when the player uses the scan's.
  await page.route(/\/editions\/e1\/audio-tracks$/, (r) =>
    listed
      ? r.fulfill({
          json: listed.map((t, index) => ({ index, title: null, language: null, default: false, ...t })),
        })
      : r.fulfill({ status: 404, json: { error: "not_found", message: "no" } }),
  );
  await page.route(/\/api\/v1\/movies\/m1$/, (r) => r.fulfill({ json: film(codecs, segments * SEG_SECS) }));
  await page.route(/\/editions\/e1\/subtitles(\?.*)?$/, (r) => r.fulfill({ json: [] }));
  await page.route(/\/editions\/e1\/stream\.m3u8/, (r) => {
    const u = new URL(r.request().url());
    seen.playlists.push(u);
    const sid = u.searchParams.get("session");
    const audio = u.searchParams.get("audio");
    let body = `#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-TARGETDURATION:${SEG_SECS}\n#EXT-X-MEDIA-SEQUENCE:0\n`;
    for (let i = 0; i < segments; i++) body += `#EXTINF:${SEG_SECS}.000000,\nstream/${sid}/${i}.ts?audio=${audio}\n`;
    body += "#EXT-X-ENDLIST\n";
    return r.fulfill({ status: 200, contentType: "application/vnd.apple.mpegurl", body });
  });
  await page.route(/\/editions\/e1\/stream\/[^/]+\/\d+\.ts/, (r) => {
    const n = Number(/\/(\d+)\.ts/.exec(r.request().url())![1]);
    seen.segments.push(n);
    return media
      ? r.fulfill({ status: 200, contentType: "video/mp2t", body: media.segs[n % SEGMENTS] })
      : r.fulfill({ status: 404, body: "no media in this run" });
  });
  await page.route(/\/editions\/e1\/stream\/[^/]+\/end$/, (r) => {
    seen.ends.push(r.request().url());
    return r.fulfill({ status: 204 });
  });
  await page.route(/\/editions\/e1\/video/, (r) => {
    seen.files++;
    return media
      ? r.fulfill({ status: 200, contentType: "video/mp4", body: media.mp4 })
      : r.fulfill({ status: 404, body: "no media in this run" });
  });
  return seen;
}

async function openPlayer(page: Page) {
  await page.goto("/watch/movie/m1/e1");
  await expect(page.locator("video.watch-video")).toBeVisible();
}

/** Play muted (headless autoplay) and wait for the clock to pass `secs`. */
async function playsPast(page: Page, secs: number) {
  await page.evaluate(() => {
    const v = document.querySelector("video") as HTMLVideoElement;
    v.muted = true;
    return v.play().catch(() => {});
  });
  await expect
    .poll(() => page.evaluate(() => (document.querySelector("video") as HTMLVideoElement).currentTime), {
      timeout: 20_000,
    })
    .toBeGreaterThan(secs);
}

test.describe("SKADI-T-0812 the AAC stream in the web player", () => {
  test("a file with AAC audio plays from the file, not the stream", async ({ page }) => {
    const seen = await mockFilm(page, ["aac"]);
    await openPlayer(page);
    await expect(page.locator("video.watch-video")).toHaveAttribute("data-source", "file");
    await expect.poll(() => seen.files).toBeGreaterThan(0);
    expect(seen.playlists).toHaveLength(0);
    await expect(page.locator(".watch-audio")).toHaveCount(0);
  });

  for (const codec of ["ac3", "dts", "truehd"]) {
    test(`a file with ${codec} audio plays the stream`, async ({ page }) => {
      const seen = await mockFilm(page, [codec]);
      await openPlayer(page);
      await expect(page.locator("video.watch-video")).toHaveAttribute("data-source", "stream");
      await expect.poll(() => seen.playlists.length).toBeGreaterThan(0);
      const pl = seen.playlists[0];
      expect(pl.searchParams.get("audio")).toBe("0");
      expect(pl.searchParams.get("session")).toMatch(/^[0-9a-f-]{36}$/);
      expect(seen.files).toBe(0);
      // No "no sound" warning: the stream has sound.
      await expect(page.getByText(/no sound/)).toHaveCount(0);
      await expect.poll(() => seen.segments.length).toBeGreaterThan(0);
    });
  }

  test("the stream plays with sound and a seek asks for the segment there", async ({ page }) => {
    test.skip(!media, "no working ffmpeg: printed SKIPPED above");
    const seen = await mockFilm(page, ["ac3"]);
    await openPlayer(page);
    await playsPast(page, 1);
    const audio = await page.evaluate(
      () => (document.querySelector("video") as any).webkitAudioDecodedByteCount as number | undefined,
    );
    if (audio !== undefined) expect(audio, "decoded audio bytes").toBeGreaterThan(0);
    // 9 s is in the third segment (8 to 12 s).
    await page.evaluate(() => {
      (document.querySelector("video") as HTMLVideoElement).currentTime = 9;
    });
    await expect.poll(() => seen.segments).toContain(2);
    await playsPast(page, 9.5);
  });

  test("the resume position is where the stream starts", async ({ page }) => {
    // A 10 minute film (the resume rule refuses the first 15 s and the last
    // minute), saved at 21 s: the sixth segment (20 to 24 s).
    const seen = await mockFilm(page, ["ac3"], 150);
    await page.addInitScript(() => localStorage.setItem("skadi.watch.movie:m1:e1", "21.0"));
    await openPlayer(page);
    await expect.poll(() => seen.segments.length).toBeGreaterThan(0);
    expect(seen.segments[0], "hls.js starts at the saved position's segment").toBe(5);
  });

  test("choosing another audio track restarts the stream on it at the same time", async ({ page }) => {
    const seen = await mockFilm(page, ["ac3", "dts"]);
    await openPlayer(page);
    await expect.poll(() => seen.playlists.length).toBe(1);
    const select = page.locator(".watch-audio select");
    await expect(select).toBeVisible();
    await select.selectOption("1");
    await expect.poll(() => seen.playlists.length).toBe(2);
    const [first, second] = seen.playlists;
    expect(second.searchParams.get("audio")).toBe("1");
    expect(second.searchParams.get("session"), "one session per player").toBe(first.searchParams.get("session"));
  });

  // Serenity (Dylan, 2026-12-22): DTS 5.1 first (the film), two AC-3 stereo
  // commentaries after, none titled. The player must stream the film's own
  // track, not fall to the first one the browser can play.
  test("a DTS film with playable AC-3 commentaries streams the film's track", async ({ page }) => {
    const listed = [
      { codec: "dts", channels: 6 },
      { codec: "ac3", channels: 2 },
      { codec: "ac3", channels: 2 },
    ];
    const seen = await mockFilm(page, ["dts", "ac3", "ac3"], SEGMENTS, listed);
    await openPlayer(page);
    await expect(page.locator("video.watch-video")).toHaveAttribute("data-source", "stream");
    await expect.poll(() => seen.playlists.length).toBeGreaterThan(0);
    expect(seen.playlists[0].searchParams.get("audio"), "the film's track").toBe("0");
    const select = page.locator(".watch-audio select");
    await expect(select).toHaveValue("0");
    await expect(select.locator("option")).toHaveText([
      "1 · dts 5.1 · default",
      "2 · ac3 stereo",
      "3 · ac3 stereo",
    ]);
  });

  test("the track picker names a commentary and the file's default track plays", async ({ page }) => {
    const listed = [
      { codec: "ac3", channels: 2, title: "Commentary", language: "eng" },
      { codec: "dts", channels: 6, language: "eng", default: true },
    ];
    const seen = await mockFilm(page, ["ac3", "dts"], SEGMENTS, listed);
    await openPlayer(page);
    await expect.poll(() => seen.playlists.length).toBeGreaterThan(0);
    expect(seen.playlists[0].searchParams.get("audio"), "the flagged track").toBe("1");
    const select = page.locator(".watch-audio select");
    await expect(select).toHaveValue("1");
    await expect(select.locator("option")).toHaveText([
      "1 · Commentary · eng · ac3 stereo",
      "2 · eng · dts 5.1 · default",
    ]);
  });

  test("leaving the player ends the stream session", async ({ page }) => {
    const seen = await mockFilm(page, ["ac3"]);
    await openPlayer(page);
    await expect.poll(() => seen.playlists.length).toBeGreaterThan(0);
    const sid = seen.playlists[0].searchParams.get("session")!;
    await page.locator('a[href="/movies/m1"]').first().click();
    await expect.poll(() => seen.ends.length).toBeGreaterThan(0);
    expect(seen.ends[0]).toContain(`/stream/${sid}/end`);
  });

  test("a file the browser plays does not end any stream when left", async ({ page }) => {
    const seen = await mockFilm(page, ["aac"]);
    await openPlayer(page);
    await expect.poll(() => seen.files).toBeGreaterThan(0);
    await page.locator('a[href="/movies/m1"]').first().click();
    await page.waitForTimeout(500);
    expect(seen.ends).toHaveLength(0);
  });
});
