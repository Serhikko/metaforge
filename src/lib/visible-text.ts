// Untrusted strings (file names, metadata values) can carry characters that are invisible or that reorder
// text: controls, bidirectional overrides such as U+202E, zero-width characters, variation selectors,
// fillers, soft hyphens and so on. visibleText() replaces each one with a marker like "<U+202E>" so the
// user sees exactly what is there. Always render the result as a React text node, never as HTML.
//
// The set is defined by Unicode properties rather than a hand-written list, so it stays complete:
// Cc (controls, including TAB/LF/CR), Cf (format characters, bidi controls), Default_Ignorable_Code_Point
// (everything renderers draw as nothing), Zl/Zp (line and paragraph separators), Co (private use),
// Cs (unpaired surrogates) and noncharacters. U+2800 (Braille blank) is added because it draws as an empty cell.
// A future multi-line metadata view that wants real line breaks must opt in explicitly.

const HIDDEN = /[\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\p{Zl}\p{Zp}\p{Co}\p{Cs}\p{Noncharacter_Code_Point}]/u;
const BRAILLE_BLANK = 0x2800;

function isHidden(character: string): boolean {
  return character.codePointAt(0) === BRAILLE_BLANK || HIDDEN.test(character);
}

function marker(character: string): string {
  const codePoint = character.codePointAt(0) ?? 0;
  return `<U+${codePoint.toString(16).toUpperCase().padStart(4, "0")}>`;
}

export function visibleText(value: string, maxLength = 4096): string {
  if (maxLength <= 0) return "";
  let shown = "";
  let consumedUtf16 = 0;
  // for...of walks code points, so astral characters (tags, variation selectors supplement) are handled whole.
  // Stop as soon as maxLength is reached so a multi-megabyte metadata value cannot freeze the webview (W2).
  for (const character of value) {
    const piece = isHidden(character) ? marker(character) : character;
    if (shown.length + piece.length > maxLength) {
      if (shown.length === 0) {
        shown = piece.slice(0, maxLength);
      }
      const remaining = value.length - consumedUtf16;
      return `${shown}... (${remaining} more characters)`;
    }
    shown += piece;
    consumedUtf16 += character.length;
  }
  return shown;
}

// True if the value contains a hidden character, or if it is too long to have been examined completely:
// a value that was not fully checked must not be presented as free of hidden characters.
export function hasHiddenCharacters(value: string, maxScan = 65_536): boolean {
  let scanned = 0;
  for (const character of value) {
    if (isHidden(character)) return true;
    scanned += character.length;
    if (scanned >= maxScan) return scanned < value.length;
  }
  return false;
}
