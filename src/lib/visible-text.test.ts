import { describe, expect, it } from "vitest";
import { hasHiddenCharacters, visibleText } from "@/lib/visible-text";

// Characters are built from code points so that this file holds none of them literally.
const char = (codePoint: number) => String.fromCodePoint(codePoint);

describe("visibleText", () => {
  it("leaves ordinary text alone, including letters of other scripts and emoji", () => {
    expect(visibleText("Report 2024 – Zürich, 東京 🙂")).toBe("Report 2024 – Zürich, 東京 🙂");
  });

  it("marks a right-to-left override that would reorder a file name", () => {
    expect(visibleText(`invoice${char(0x202e)}fdp.exe`)).toBe("invoice<U+202E>fdp.exe");
  });

  it("marks zero-width, soft hyphen, byte order mark and word joiner characters", () => {
    const value = `a${char(0x200b)}b${char(0xad)}c${char(0xfeff)}d${char(0x2060)}e`;
    expect(visibleText(value)).toBe("a<U+200B>b<U+00AD>c<U+FEFF>d<U+2060>e");
  });

  it("marks controls, line breaks and separators instead of drawing them", () => {
    expect(visibleText(`one\ntwo\tthree${char(0x2028)}four${char(0x7f)}`)).toBe("one<U+000A>two<U+0009>three<U+2028>four<U+007F>");
  });

  it("marks astral invisible characters whole: tag characters and variation selectors", () => {
    expect(visibleText(`x${char(0xe0041)}y${char(0xe0100)}`)).toBe("x<U+E0041>y<U+E0100>");
  });

  it("marks private use characters and the Braille blank", () => {
    expect(visibleText(`${char(0xe000)}${char(0x2800)}`)).toBe("<U+E000><U+2800>");
  });

  it("stops at the limit and says how much was left out", () => {
    expect(visibleText("abcdefghij", 4)).toBe("abcd... (6 more characters)");
  });

  it("never cuts a marker in two at the limit", () => {
    expect(visibleText(`ab${char(0x202e)}cd`, 5)).toBe("ab... (3 more characters)");
  });

  it("shows the start of a marker when the limit is smaller than one marker", () => {
    expect(visibleText(`${char(0x202e)}x`, 3)).toBe("<U+... (2 more characters)");
  });

  it("returns nothing for a limit of zero", () => {
    expect(visibleText("abc", 0)).toBe("");
  });

  it("reads a multi-megabyte value only up to the limit", () => {
    const huge = "a".repeat(5_000_000);
    expect(visibleText(huge, 10)).toBe("aaaaaaaaaa... (4999990 more characters)");
  });
});

describe("hasHiddenCharacters", () => {
  it("is false for ordinary text", () => {
    expect(hasHiddenCharacters("Quarterly report.docx")).toBe(false);
  });

  it("is true for a bidi override or a zero-width space", () => {
    expect(hasHiddenCharacters(`a${char(0x202e)}b`)).toBe(true);
    expect(hasHiddenCharacters(`a${char(0x200b)}b`)).toBe(true);
  });

  it("does not call a value clean when it was too long to examine completely", () => {
    expect(hasHiddenCharacters("a".repeat(100), 10)).toBe(true);
    expect(hasHiddenCharacters("a".repeat(10), 10)).toBe(false);
  });
});
