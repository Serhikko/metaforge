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
  let shown = "";
  // for...of walks code points, so astral characters (tags, variation selectors supplement) are handled whole.
  for (const character of value) {
    shown += isHidden(character) ? marker(character) : character;
  }
  return shown.length > maxLength ? `${shown.slice(0, maxLength)}... (${shown.length - maxLength} more characters)` : shown;
}

export function hasHiddenCharacters(value: string): boolean {
  for (const character of value) {
    if (isHidden(character)) return true;
  }
  return false;
}
