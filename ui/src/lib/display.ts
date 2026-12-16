// The one helper every piece of text from outside QFO goes through before it
// is shown: file and folder names, tags, drive and phone names, error
// messages and fixes, log lines, announcements (finding C2-L3).
//
// It removes bidirectional controls (a right-to-left override in a file name
// would reverse the whole error message around it), invisible format
// characters and control characters other than line breaks and tabs. The
// elements showing such text also isolate it (`dir="auto"` /
// `unicode-bidi: isolate`, class `ext` in app.css), so a right-to-left name
// cannot reorder the sentence it sits in.
//
// The characters are written as escapes: no literal bidi control character
// may appear in the repository.

/** Bidi controls, zero-width and other invisible format characters (as the backend's `is_deceptive_char`). */
const DECEPTIVE = /[\u061c\u200b-\u200f\u202a-\u202e\u2060-\u2064\u2066-\u2069\u206a-\u206f\ufeff\ufff9-\ufffb]/g;
/** C0 and C1 controls except tab and line breaks. */
const CONTROL = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f]/g;

/** Text from outside QFO, safe to show. */
export function safeText(s: string | null | undefined): string {
  return (s ?? "").replace(DECEPTIVE, "").replace(CONTROL, "");
}
