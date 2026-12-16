// C2-L3: every piece of text from outside QFO is shown through safeText().
// Plain JavaScript: it reads the components with Node's fs.
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { safeText } from "../display";

const RLO = String.fromCodePoint(0x202e);
const UI = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

describe("safeText (C2-L3)", () => {
  it("removes bidi controls, so a name cannot reverse the message around it", () => {
    const name = `${RLO}gnp.exe`;
    expect(safeText(`cannot read '${name}' (track 2)`)).toBe("cannot read 'gnp.exe' (track 2)");
    for (const cp of [0x202a, 0x202b, 0x202c, 0x202d, 0x202e, 0x2066, 0x2067, 0x2068, 0x2069, 0x200e, 0x200f, 0x061c]) {
      expect(safeText(`a${String.fromCodePoint(cp)}b`)).toBe("ab");
    }
  });
  it("removes invisible and control characters but keeps line breaks, tabs and real text", () => {
    expect(safeText(`a${String.fromCodePoint(0x200b)}b${String.fromCodePoint(0xfeff)}c\u0007d`)).toBe("abcd");
    expect(safeText("line 1\nline 2\tx")).toBe("line 1\nline 2\tx");
    expect(safeText("שלום · 日本語 · Ünïcödé 🎵")).toBe("שלום · 日本語 · Ünïcödé 🎵");
    expect(safeText(null)).toBe("");
    expect(safeText(undefined)).toBe("");
  });
});

function svelteFiles(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? svelteFiles(join(dir, e.name)) : e.name.endsWith(".svelte") ? [join(dir, e.name)] : [],
  );
}

/** The component source without its `<tag ...>...</tag>` blocks (any case), so only markup is checked. */
function withoutBlocks(src, tag) {
  const lower = src.toLowerCase();
  let out = "";
  let at = 0;
  for (;;) {
    const open = lower.indexOf("<" + tag, at);
    if (open < 0) return out + src.slice(at);
    const close = lower.indexOf("</" + tag, open);
    out += src.slice(at, open);
    if (close < 0) return out;
    const end = lower.indexOf(">", close);
    at = end < 0 ? src.length : end + 1;
  }
}

describe("every text surface uses safeText (C2-L3)", () => {
  // Backend text: messages and fixes of errors and issues, names of files,
  // folders, drives, phones and queues, tags, sources and log text.
  const EXTERNAL = /\{([^{}#/:@]*\.(message|fix|name|folder|volume_name|phone_name|title|artist|album|source|text|queueName)\b[^{}]*)\}/g;
  it("no component shows backend text without it", () => {
    const bad = [];
    for (const f of svelteFiles(UI)) {
      const markup = withoutBlocks(withoutBlocks(readFileSync(f, "utf8"), "script"), "style");
      for (const m of markup.matchAll(EXTERNAL)) {
        const expr = m[1].trim();
        // An attribute's value ({...} right after "="): a condition or handler, not shown text.
        if (markup[m.index - 1] === "=") continue;
        if (expr.startsWith("safeText(") || /^(s|t|c|item|tab)\.(title|label|text)$/.test(expr)) continue;
        bad.push(`${f.slice(UI.length + 1)}: {${expr}}`);
      }
    }
    expect(bad).toEqual([]);
  });
});
