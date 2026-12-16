// A messy, realistic test music library, made from a fixed seed.
//
// Tagged MP3s (ID3v2.4, UTF-8) built on QFO's own silent test fixture,
// untagged WAVs with unique samples, multi-disc albums whose file names sort
// wrongly, missing track numbers, a compilation, duplicate file names in
// different folders, non-English and emoji names, shell metacharacters,
// deep folders, and junk that is not music (images, text, an empty file).
// Every audio file's bytes are unique, so checksums tell them apart.
//
// Usage: node e2e/make-library.mjs <folder> [--seed N] [--extra N]

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const FIXTURES = join(HERE, "../../crates/qfo-core/tests/fixtures");

/** A small fast seeded random generator (mulberry32). */
export function rng(seed) {
  let a = seed >>> 0;
  const next = () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  return {
    next,
    int: (n) => Math.floor(next() * n),
    pick: (list) => list[Math.floor(next() * list.length)],
    shuffle(list) {
      const a2 = [...list];
      for (let i = a2.length - 1; i > 0; i--) {
        const j = Math.floor(next() * (i + 1));
        [a2[i], a2[j]] = [a2[j], a2[i]];
      }
      return a2;
    },
  };
}

function syncsafe(n) {
  return Buffer.from([(n >>> 21) & 0x7f, (n >>> 14) & 0x7f, (n >>> 7) & 0x7f, n & 0x7f]);
}

function textFrame(id, value) {
  const body = Buffer.concat([Buffer.from([3]), Buffer.from(value, "utf8")]); // 3 = UTF-8
  return Buffer.concat([Buffer.from(id, "latin1"), syncsafe(body.length), Buffer.from([0, 0]), body]);
}

/** An ID3v2.4 tag with the given text frames. */
export function id3(tags) {
  const map = { title: "TIT2", artist: "TPE1", album: "TALB", albumArtist: "TPE2", track: "TRCK", disc: "TPOS", year: "TDRC" };
  const frames = [];
  for (const [k, id] of Object.entries(map)) if (tags[k] !== undefined) frames.push(textFrame(id, String(tags[k])));
  if (tags.compilation) frames.push(textFrame("TCMP", "1"));
  const body = Buffer.concat(frames);
  const header = Buffer.concat([Buffer.from("ID3"), Buffer.from([4, 0, 0]), syncsafe(body.length)]);
  return Buffer.concat([header, body]);
}

/** A short mono 8 kHz WAV whose samples come from `r` (unique per file). */
export function wav(r, ms = 200) {
  const n = Math.floor((8000 * ms) / 1000);
  const data = Buffer.alloc(n * 2);
  for (let i = 0; i < n; i++) data.writeInt16LE(r.int(512) - 256, i * 2);
  const h = Buffer.alloc(44);
  h.write("RIFF", 0);
  h.writeUInt32LE(36 + data.length, 4);
  h.write("WAVE", 8);
  h.write("fmt ", 12);
  h.writeUInt32LE(16, 16);
  h.writeUInt16LE(1, 20); // PCM
  h.writeUInt16LE(1, 22); // mono
  h.writeUInt32LE(8000, 24);
  h.writeUInt32LE(16000, 28);
  h.writeUInt16LE(2, 32);
  h.writeUInt16LE(16, 34);
  h.write("data", 36);
  h.writeUInt32LE(data.length, 40);
  return Buffer.concat([h, data]);
}

export function sha256(buf) {
  return createHash("sha256").update(buf).digest("hex");
}

/**
 * Writes the library into `root`. Returns { files: [{ rel, sha256, audio }], audio: n }.
 * Names are safe on Windows, macOS and Linux.
 */
export function makeLibrary(root, { seed = 20261216, extra = 0 } = {}) {
  const r = rng(seed);
  const mp3 = readFileSync(join(FIXTURES, "tiny.mp3"));
  const files = [];
  const put = (rel, bytes, audio = true) => {
    const p = join(root, rel);
    mkdirSync(dirname(p), { recursive: true });
    writeFileSync(p, bytes, { flag: "wx" }); // a new file in the run's own folder, never an existing one
    files.push({ rel: relative(root, p).split("\\").join("/"), sha256: sha256(bytes), audio });
  };
  const song = (rel, tags) => put(rel, Buffer.concat([id3(tags), mp3]));

  // A two-disc album whose folders and file names sort the wrong way.
  const lanterns = { artist: "The Lanterns", album: "Night Drive", year: 2019 };
  const d1 = ["Ignition", "Headlights", "Overpass", "Neon Rain", "Last Exit", "Static", "Mile 10", "Rear View", "Drive-Thru", "Tunnel"];
  for (const [i, t] of r.shuffle(d1.map((t, i) => [i, t]))) {
    song(`Music/The Lanterns/Night Drive/CD1/track ${i + 1}.mp3`, { ...lanterns, title: t, track: `${i + 1}/10`, disc: "1/2" });
  }
  for (const [i, t] of ["Dawn", "Parked", "Home"].entries()) {
    song(`Music/The Lanterns/Night Drive/cd 2/${t}.mp3`, { ...lanterns, title: t, track: i + 1, disc: "2/2" });
  }
  // Missing track numbers and a partial album.
  for (const t of ["Moss", "Fern", "Lichen"]) {
    song(`Music/Garden Party/Untitled sessions/${t}.mp3`, { artist: "Garden Party", album: "Untitled sessions", title: t });
  }
  // A compilation: track artists differ, album artist "Various Artists".
  const hits = [["Sunburn", "Kai Rivers"], ["Waves", "The Tidal Band"], ["Ice Cream", "Lola Fresh"], ["Flip Flops", "DJ Sandy"]];
  for (const [i, [t, a]] of hits.entries()) {
    song(`Music/Compilations/Summer Hits 2024/0${i + 1} ${t}.mp3`, {
      artist: a, album: "Summer Hits 2024", albumArtist: "Various Artists", title: t, track: i + 1, compilation: true,
    });
  }
  // The same file name in two albums.
  song("Music/Duplicates/Album A/01 Intro.mp3", { artist: "Echo", album: "Album A", title: "Intro", track: 1 });
  song("Music/Duplicates/Album B/01 Intro.mp3", { artist: "Echo", album: "Album B", title: "Intro", track: 1 });
  // Non-English, emoji, accents, shell metacharacters, quotes, long names.
  song("Music/International/夜明けの歌.mp3", { artist: "ひかり", album: "朝", title: "夜明けの歌", track: 1 });
  song("Music/International/أغنية الصباح.mp3", { artist: "فرقة", album: "صباح", title: "أغنية الصباح", track: 1 });
  song("Music/International/Café del Mar (été).mp3", { artist: "Zoë Ångström", album: "Été", title: "Café del Mar", track: 2 });
  song("Music/International/🎵 Party Time 🎉.mp3", { artist: "Emoji Crew 😀", album: "Fun", title: "Party Time 🎉", track: 1 });
  song("Music/Odd names/Rock & Roll $HOME `x` (live) [remaster] {1}.mp3", { artist: "The Odd Ones", album: "Odd", title: "Rock & Roll", track: 1 });
  song("Music/Odd names/it's 'quoted' ; echo hi.mp3", { artist: "The Odd Ones", album: "Odd", title: "Quoted", track: 2 });
  song(`Music/Odd names/${"Very long name ".repeat(8).trim()}.mp3`, { artist: "The Odd Ones", album: "Odd", title: "Long", track: 3 });
  song("Music/a/b/c/d/e/f/deep.mp3", { artist: "Deep", album: "Down", title: "Deep", track: 1 });
  // Untagged recordings whose names sort badly as text.
  for (const n of [1, 2, 12, 3]) put(`Music/Voice memos/Voice memo ${n}.wav`, wav(r));
  // Not music: QFO must leave these out.
  put("Music/The Lanterns/Night Drive/cover.jpg", Buffer.from(Array.from({ length: 512 }, () => r.int(256))), false);
  put("Music/notes.txt", Buffer.from("not music\n"), false);
  put("Music/desktop.ini", Buffer.from("[.ShellClassInfo]\n"), false);
  put("Music/Odd names/empty.mp3", Buffer.alloc(0), false);
  // Extra tracks for bigger runs (the simulation).
  for (let i = 0; i < extra; i++) {
    const a = `Artist ${String(r.int(50)).padStart(2, "0")}`;
    song(`Music/Bulk/${a}/Album ${i % 7}/${i} ${r.int(1e6)}.mp3`, { artist: a, album: `Album ${i % 7}`, title: `Song ${i}`, track: (i % 15) + 1 });
  }
  return { files, audio: files.filter((f) => f.audio).length };
}
