// Synthetic fixtures for the end-to-end check (scripts/check-e2e.mjs), and the independent readers that
// check what the app saved: the bundled ExifTool and qpdf, a ZIP reader and file hashes.
//
// Every fixture carries a script-injection payload in as many text fields as its format allows, plus a
// right-to-left override and a line break. All names and values are fictional. Special characters are
// built from code points, so this file stays plain ASCII.
//
// Usage (normally run by scripts/check-e2e.ps1):
//   node scripts/check-e2e.mjs fixtures <work folder>
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, extname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { deflateRawSync, deflateSync, inflateRawSync } from "node:zlib";

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const EXIFTOOL = join(repoRoot, "src-tauri", "resources", "exiftool", "exiftool.exe");
export const QPDF = join(repoRoot, "src-tauri", "resources", "qpdf", "bin", "qpdf.exe");
const OOXML_SAMPLES = join(repoRoot, "src-tauri", "tests", "fixtures", "ooxml");

// ---------------------------------------------------------------------------------------------------
// The payload
// ---------------------------------------------------------------------------------------------------

export const RLO = String.fromCodePoint(0x202e);
const BOM = String.fromCodePoint(0xfeff);
const LF = String.fromCharCode(10);
/** Markup that would run script if the page ever parsed metadata as HTML. */
export const PAYLOAD =
  `"><img src=x onerror="window.__xss=1"><script>window.__xss=1</script>` +
  `<a href="javascript:window.__xss=1">x</a>${RLO}fdp.exe${LF}second line`;
/** How the payload's start must read on the page: as text. */
export const PAYLOAD_TEXT = "<img src=x onerror=";
/** How the page must show the right-to-left override: as a visible marker. */
export const RLO_MARK = "<U+202E>";
/** What the independent readers look for in a saved file: any trace of the payload. */
export const PAYLOAD_TRACE = "onerror";

const withPayload = (label) => `${label} ${PAYLOAD}`;
export const VALUES = {
  title: withPayload("Harbour survey"),
  author: withPayload("Alex Mercer"),
  subject: withPayload("Northwind field notes"),
  keywords: withPayload("survey, northwind"),
  description: withPayload("Draft for review"),
  comment: withPayload("Checked by the lab"),
  company: withPayload("Northwind Research Lab"),
  manager: withPayload("Morgan Hale"),
  copyright: withPayload("Northwind Research Lab"),
  software: withPayload("Synthetic Editor 1.0"),
};

// The same rule as src/lib/visible-text.ts: characters that are invisible or reorder text become markers.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\p{Zl}\p{Zp}\p{Co}\p{Cs}\p{Noncharacter_Code_Point}]/u;
export function visibleText(value) {
  let shown = "";
  for (const character of value) {
    const code = character.codePointAt(0);
    shown += code === 0x2800 || HIDDEN.test(character) ? `<U+${code.toString(16).toUpperCase().padStart(4, "0")}>` : character;
  }
  return shown;
}

// ---------------------------------------------------------------------------------------------------
// Bytes
// ---------------------------------------------------------------------------------------------------

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

export function crc32(bytes) {
  let c = 0xffffffff;
  for (const byte of bytes) c = CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

export const sha256 = (path) => createHash("sha256").update(readFileSync(path)).digest("hex");

const be16 = (value) => {
  const out = Buffer.alloc(2);
  out.writeUInt16BE(value);
  return out;
};
const be32 = (value) => {
  const out = Buffer.alloc(4);
  out.writeUInt32BE(value >>> 0);
  return out;
};
const le16 = (value) => {
  const out = Buffer.alloc(2);
  out.writeUInt16LE(value);
  return out;
};
const le32 = (value) => {
  const out = Buffer.alloc(4);
  out.writeUInt32LE(value >>> 0);
  return out;
};
const ascii = (text) => Buffer.from(text, "latin1");
/** UTF-16 little-endian with a byte-order mark. */
const utf16leWithBom = (text) => Buffer.concat([Buffer.from([0xff, 0xfe]), Buffer.from(text, "utf16le")]);

// ---------------------------------------------------------------------------------------------------
// ZIP (Office files)
// ---------------------------------------------------------------------------------------------------

/** Every entry of a ZIP archive, in central-directory order, uncompressed. */
export function readZip(bytes) {
  let end = -1;
  for (let at = bytes.length - 22; at >= Math.max(0, bytes.length - 65_557); at--) {
    if (bytes.readUInt32LE(at) === 0x06054b50) {
      end = at;
      break;
    }
  }
  if (end < 0) throw new Error("not a ZIP archive");
  const count = bytes.readUInt16LE(end + 10);
  let at = bytes.readUInt32LE(end + 16);
  const entries = [];
  for (let index = 0; index < count; index++) {
    if (bytes.readUInt32LE(at) !== 0x02014b50) throw new Error("damaged central directory");
    const method = bytes.readUInt16LE(at + 10);
    const packedSize = bytes.readUInt32LE(at + 20);
    const nameLength = bytes.readUInt16LE(at + 28);
    const extraLength = bytes.readUInt16LE(at + 30);
    const commentLength = bytes.readUInt16LE(at + 32);
    const local = bytes.readUInt32LE(at + 42);
    const name = bytes.subarray(at + 46, at + 46 + nameLength).toString("utf8");
    const start = local + 30 + bytes.readUInt16LE(local + 26) + bytes.readUInt16LE(local + 28);
    const packed = bytes.subarray(start, start + packedSize);
    if (method !== 0 && method !== 8) throw new Error(`${name}: compression method ${method}`);
    entries.push({ name, data: method === 0 ? Buffer.from(packed) : inflateRawSync(packed) });
    at += 46 + nameLength + extraLength + commentLength;
  }
  return entries;
}

/** A ZIP archive as Office writes one: deflated entries dated 1980-01-01, no extra fields. */
export function writeZip(entries) {
  const parts = [];
  const directory = [];
  let offset = 0;
  for (const { name, data } of entries) {
    const nameBytes = Buffer.from(name, "utf8");
    const packed = deflateRawSync(data);
    const crc = crc32(data);
    const common = Buffer.concat([le16(20), le16(0), le16(8), le16(0), le16(0x21), le32(crc), le32(packed.length), le32(data.length), le16(nameBytes.length), le16(0)]);
    parts.push(le32(0x04034b50), common, nameBytes, packed);
    directory.push(le32(0x02014b50), le16(20), common, le16(0), le16(0), le16(0), le32(0), le32(offset), nameBytes);
    offset += 30 + nameBytes.length + packed.length;
  }
  const directoryBytes = Buffer.concat(directory);
  const end = Buffer.concat([le32(0x06054b50), le16(0), le16(0), le16(entries.length), le16(entries.length), le32(directoryBytes.length), le32(offset), le16(0)]);
  return Buffer.concat([...parts, directoryBytes, end]);
}

const xmlText = (text) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const xmlAttribute = (text) =>
  xmlText(text).replace(/"/g, "&quot;").replace(/\n/g, "&#10;").replace(/\r/g, "&#13;").replace(/\t/g, "&#9;");

/** Sets an element's text, adding the element before `beforeClose` when the part has none. */
function setElement(xml, name, value, beforeClose) {
  const pattern = new RegExp(`<${name}(\\s[^>]*)?(?:/>|>[^<]*</${name}>)`);
  const element = (attributes = "") => `<${name}${attributes}>${xmlText(value)}</${name}>`;
  if (pattern.test(xml)) return xml.replace(pattern, (_match, attributes) => element(attributes ?? ""));
  if (!xml.includes(beforeClose)) throw new Error(`no ${beforeClose} to add ${name} before`);
  return xml.replace(beforeClose, () => `${element()}${beforeClose}`);
}

function replaceOnce(xml, from, to) {
  if (!xml.includes(from)) throw new Error(`expected ${JSON.stringify(from)} in the part`);
  return xml.replace(from, () => to);
}

function replaceEvery(xml, from, to) {
  if (!xml.includes(from)) throw new Error(`expected ${JSON.stringify(from)} in the part`);
  return xml.split(from).join(to);
}

/** Copies a checked-in Office sample with each of its parts passed through `edit(name, text)`. */
function officeFrom(sample, edits) {
  const entries = readZip(readFileSync(join(OOXML_SAMPLES, sample)));
  const seen = new Set();
  const changed = entries.map(({ name, data }) => {
    const edit = edits[name];
    if (!edit) return { name, data };
    seen.add(name);
    return { name, data: Buffer.from(edit(data.toString("utf8")), "utf8") };
  });
  for (const name of Object.keys(edits)) if (!seen.has(name)) throw new Error(`${sample} has no ${name}`);
  return writeZip(changed);
}

const CORE_CLOSE = "</cp:coreProperties>";
const coreProperties = (fields) => (xml) => {
  let out = xml;
  for (const [element, value] of fields) out = setElement(out, element, value, CORE_CLOSE);
  return out;
};
const appProperties = (xml) => setElement(setElement(xml, "Company", VALUES.company, "</Properties>"), "Manager", VALUES.manager, "</Properties>");
const customProperties = (xml) => {
  const out = replaceOnce(xml, "<vt:lpwstr>NW-2026-01</vt:lpwstr>", `<vt:lpwstr>${xmlText(withPayload("NW-2026-01"))}</vt:lpwstr>`);
  const reviewer = `<property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="Reviewer"><vt:lpwstr>${xmlText(VALUES.author)}</vt:lpwstr></property>`;
  return replaceOnce(out, "</Properties>", `${reviewer}</Properties>`);
};
const FULL_CORE = [
  ["dc:title", VALUES.title],
  ["dc:subject", VALUES.subject],
  ["dc:creator", VALUES.author],
  ["cp:keywords", VALUES.keywords],
  ["dc:description", VALUES.description],
  ["cp:lastModifiedBy", VALUES.author],
];

// ---------------------------------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------------------------------

/** PDF text as UTF-16BE with a byte-order mark, in hex: every character survives as it is. */
function pdfText(text) {
  let hex = "FEFF";
  for (let index = 0; index < text.length; index++) hex += text.charCodeAt(index).toString(16).toUpperCase().padStart(4, "0");
  return `<${hex}>`;
}

function pdfStream(dictionary, data) {
  const bytes = Buffer.isBuffer(data) ? data : Buffer.from(data, "utf8");
  return Buffer.concat([ascii(`<< ${dictionary} /Length ${bytes.length} >>\nstream\n`), bytes, ascii("\nendstream")]);
}

function xmpPacket(fields) {
  return [
    `<?xpacket begin="${BOM}" id="W5M0MpCehiHzreSzNTczkc9d"?>`,
    `<x:xmpmeta xmlns:x="adobe:ns:meta/">`,
    `<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">`,
    `<rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:pdf="http://ns.adobe.com/pdf/1.3/" xmlns:xmp="http://ns.adobe.com/xap/1.0/">`,
    `<dc:title><rdf:Alt><rdf:li xml:lang="x-default">${xmlText(fields.title)}</rdf:li></rdf:Alt></dc:title>`,
    `<dc:creator><rdf:Seq><rdf:li>${xmlText(fields.author)}</rdf:li></rdf:Seq></dc:creator>`,
    `<dc:description><rdf:Alt><rdf:li xml:lang="x-default">${xmlText(fields.subject)}</rdf:li></rdf:Alt></dc:description>`,
    `<pdf:Keywords>${xmlText(fields.keywords)}</pdf:Keywords>`,
    `<pdf:Producer>${xmlText(fields.software)}</pdf:Producer>`,
    `<xmp:CreatorTool>${xmlText(fields.software)}</xmp:CreatorTool>`,
    `<xmp:CreateDate>2026-01-02T03:04:05Z</xmp:CreateDate>`,
    `</rdf:Description>`,
    `</rdf:RDF>`,
    `</x:xmpmeta>`,
    `<?xpacket end="w"?>`,
  ].join("\n");
}

/** A one-page PDF whose document information and XMP packet carry the payload. */
function buildPdf() {
  const info =
    `<< /Title ${pdfText(VALUES.title)} /Author ${pdfText(VALUES.author)} /Subject ${pdfText(VALUES.subject)} ` +
    `/Keywords ${pdfText(VALUES.keywords)} /Creator ${pdfText(VALUES.software)} /Producer ${pdfText(VALUES.software)} ` +
    `/Department ${pdfText(VALUES.company)} /CreationDate (D:20260102030405Z) /ModDate (D:20260102030405Z) >>`;
  const objects = [
    ascii("<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R >>"),
    ascii("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
    ascii("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> >>"),
    pdfStream("", "BT /F1 18 Tf 72 720 Td (Synthetic page for an end-to-end check) Tj ET"),
    pdfStream("/Type /Metadata /Subtype /XML", xmpPacket(VALUES)),
    ascii("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
    ascii(info),
  ];
  const parts = [ascii("%PDF-1.7\n"), Buffer.from([0x25, 0xe2, 0xe3, 0xcf, 0xd3, 0x0a])];
  let length = parts.reduce((sum, part) => sum + part.length, 0);
  const offsets = [];
  objects.forEach((body, index) => {
    offsets.push(length);
    const object = Buffer.concat([ascii(`${index + 1} 0 obj\n`), body, ascii("\nendobj\n")]);
    parts.push(object);
    length += object.length;
  });
  let table = `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const offset of offsets) table += `${String(offset).padStart(10, "0")} 00000 n \n`;
  const id = "8A3C5E7F9B1D2F4A6C8E0B2D4F6A8C0E";
  table += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R /Info 7 0 R /ID [<${id}><${id}>] >>\nstartxref\n${length}\n%%EOF\n`;
  parts.push(ascii(table));
  return Buffer.concat(parts);
}

// ---------------------------------------------------------------------------------------------------
// Pictures, video and audio
// ---------------------------------------------------------------------------------------------------

/**
 * An 8 x 8 grey baseline JPEG, written marker by marker: one block whose DC difference and AC run are
 * both coded with one-bit Huffman codes ("0", "0"), padded with one-bits.
 */
function buildJpeg() {
  const segment = (marker, body) => Buffer.concat([Buffer.from([0xff, marker]), be16(body.length + 2), body]);
  const huffman = (tableClass) => Buffer.concat([Buffer.from([tableClass << 4]), Buffer.from([1, ...new Array(15).fill(0)]), Buffer.from([0])]);
  return Buffer.concat([
    Buffer.from([0xff, 0xd8]),
    segment(0xe0, Buffer.concat([ascii("JFIF"), Buffer.from([0, 1, 1, 0, 0, 1, 0, 1, 0, 0])])),
    segment(0xdb, Buffer.concat([Buffer.from([0]), Buffer.alloc(64, 1)])),
    segment(0xc0, Buffer.from([8, 0, 8, 0, 8, 1, 1, 0x11, 0])),
    segment(0xc4, huffman(0)),
    segment(0xc4, huffman(1)),
    segment(0xda, Buffer.from([1, 1, 0, 0, 63, 0])),
    Buffer.from([0x3f]),
    Buffer.from([0xff, 0xd9]),
  ]);
}

/** A 16 x 16 RGB PNG with a colour gradient. */
function buildPng() {
  const width = 16;
  const height = 16;
  const rows = [];
  for (let y = 0; y < height; y++) {
    const row = [0];
    for (let x = 0; x < width; x++) row.push(x * 16, y * 16, 128);
    rows.push(Buffer.from(row));
  }
  const chunk = (type, data) => {
    const typed = Buffer.concat([ascii(type), data]);
    return Buffer.concat([be32(data.length), typed, be32(crc32(typed))]);
  };
  const header = Buffer.concat([be32(width), be32(height), Buffer.from([8, 2, 0, 0, 0])]);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(Buffer.concat(rows))),
    chunk("IEND", Buffer.alloc(0)),
  ]);
}

const mp4Box = (type, ...body) => {
  const content = Buffer.concat(body);
  return Buffer.concat([be32(content.length + 8), Buffer.isBuffer(type) ? type : ascii(type), content]);
};
const mp4FullBox = (type, flags, ...body) => mp4Box(type, be32(flags), ...body);
/** A QuickTime user-data name: the copyright sign followed by three letters. */
const quickTimeName = (letters) => Buffer.concat([Buffer.from([0xa9]), ascii(letters)]);

/** A one-second MP4 with one 16 x 16 video frame and user-data strings that carry the payload. */
function buildMp4() {
  const ftyp = mp4Box("ftyp", ascii("isom"), be32(0x200), ascii("isomiso2mp41"));
  const frame = Buffer.from(Array.from({ length: 48 }, (_, index) => (index * 37) & 0xff));
  const mdat = mp4Box("mdat", frame);
  const frameOffset = ftyp.length + 8;
  const date = 3_850_167_845; // 2026-01-02 03:04:05 UTC in seconds from 1904
  const dates = Buffer.concat([be32(date), be32(date)]);
  const matrix = Buffer.concat([0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000].map(be32));
  const mvhd = mp4FullBox("mvhd", 0, dates, be32(1000), be32(1000), be32(0x10000), Buffer.from([1, 0, 0, 0]), Buffer.alloc(8), matrix, Buffer.alloc(24), be32(2));
  const tkhd = mp4FullBox("tkhd", 3, dates, be32(1), Buffer.alloc(4), be32(1000), Buffer.alloc(16), matrix, be32(16 << 16), be32(16 << 16));
  const mdhd = mp4FullBox("mdhd", 0, dates, be32(1000), be32(1000), be16(0x55c4), Buffer.alloc(2));
  const hdlr = mp4FullBox("hdlr", 0, Buffer.alloc(4), ascii("vide"), Buffer.alloc(12), ascii("VideoHandler"), Buffer.alloc(1));
  const dinf = mp4Box("dinf", mp4FullBox("dref", 0, be32(1), mp4FullBox("url ", 1)));
  const visual = mp4Box(
    "avc1",
    Buffer.alloc(6),
    be16(1),
    Buffer.alloc(16),
    be16(16),
    be16(16),
    be32(0x480000),
    be32(0x480000),
    Buffer.alloc(4),
    be16(1),
    Buffer.alloc(32),
    be16(0x18),
    be16(0xffff),
  );
  const stbl = mp4Box(
    "stbl",
    mp4FullBox("stsd", 0, be32(1), visual),
    mp4FullBox("stts", 0, be32(1), be32(1), be32(1000)),
    mp4FullBox("stsc", 0, be32(1), be32(1), be32(1), be32(1)),
    mp4FullBox("stsz", 0, be32(0), be32(1), be32(frame.length)),
    mp4FullBox("stco", 0, be32(1), be32(frameOffset)),
  );
  const track = mp4Box("trak", tkhd, mp4Box("mdia", mdhd, hdlr, mp4Box("minf", mp4FullBox("vmhd", 1, Buffer.alloc(8)), dinf, stbl)));
  const userString = (letters, text) => {
    const bytes = Buffer.from(text, "utf8");
    return mp4Box(quickTimeName(letters), be16(bytes.length), be16(0x55c4), bytes);
  };
  const udta = mp4Box("udta", userString("nam", VALUES.title), userString("cmt", VALUES.comment), userString("day", "2026-01-02T03:04:05+0100"));
  return Buffer.concat([ftyp, mdat, mp4Box("moov", mvhd, track, udta)]);
}

/** A short WAV file whose RIFF INFO list carries the payload. */
function buildWav() {
  const samples = Buffer.from(Array.from({ length: 800 }, (_, index) => 128 + (index % 50) - 25));
  const format = Buffer.concat([le16(1), le16(1), le32(8000), le32(8000), le16(1), le16(8)]);
  const riffChunk = (id, data) => Buffer.concat([ascii(id), le32(data.length), data, data.length % 2 ? Buffer.alloc(1) : Buffer.alloc(0)]);
  const infoText = (id, text) => riffChunk(id, Buffer.concat([Buffer.from(text, "utf8"), Buffer.alloc(1)]));
  const info = Buffer.concat([
    ascii("INFO"),
    infoText("INAM", VALUES.title),
    infoText("IART", VALUES.author),
    infoText("ICMT", VALUES.comment),
    infoText("ICOP", VALUES.copyright),
    infoText("ISFT", VALUES.software),
    infoText("ICRD", "2026-01-02"),
  ]);
  const body = Buffer.concat([ascii("WAVE"), riffChunk("fmt ", format), riffChunk("LIST", info), riffChunk("data", samples)]);
  return Buffer.concat([ascii("RIFF"), le32(body.length), body]);
}

/** An MP3 file: an ID3v2.3 tag whose UTF-16 text frames carry the payload, then ten silent MPEG frames. */
function buildMp3() {
  const frame = (id, body) => Buffer.concat([ascii(id), be32(body.length), Buffer.alloc(2), body]);
  const text = (id, value) => frame(id, Buffer.concat([Buffer.from([1]), utf16leWithBom(value)]));
  const terminated = (value) => Buffer.concat([utf16leWithBom(value), Buffer.alloc(2)]);
  const frames = Buffer.concat([
    text("TIT2", VALUES.title),
    text("TPE1", VALUES.author),
    text("TALB", VALUES.subject),
    text("TCOP", VALUES.copyright),
    text("TYER", "2026"),
    frame("COMM", Buffer.concat([Buffer.from([1]), ascii("eng"), terminated(""), utf16leWithBom(VALUES.comment)])),
    frame("TXXX", Buffer.concat([Buffer.from([1]), terminated("Department"), utf16leWithBom(VALUES.company)])),
  ]);
  const size = frames.length;
  const syncsafe = Buffer.from([(size >> 21) & 0x7f, (size >> 14) & 0x7f, (size >> 7) & 0x7f, size & 0x7f]);
  const header = Buffer.concat([ascii("ID3"), Buffer.from([3, 0, 0]), syncsafe]);
  // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, no padding: 417 bytes a frame.
  const mpeg = Buffer.concat([Buffer.from([0xff, 0xfb, 0x90, 0x64]), Buffer.alloc(413)]);
  return Buffer.concat([header, frames, ...new Array(10).fill(mpeg)]);
}

// ---------------------------------------------------------------------------------------------------
// The bundled tools
// ---------------------------------------------------------------------------------------------------

/** The environment for the tools: without Perl settings that could change how ExifTool runs. */
function toolEnvironment() {
  const perl = ["PERL5LIB", "PERLLIB", "PERL5OPT"];
  return Object.fromEntries(Object.entries(process.env).filter(([name]) => !perl.includes(name.toUpperCase())));
}

/**
 * Runs the bundled ExifTool with `-config ""` first; `args` reach it on standard input (`-@ -`), one per
 * line, as the app sends them. An argument file would not do: ExifTool cannot open one whose path has
 * characters outside the ANSI code page, as the temp folder of a user profile with such a name has.
 */
export function exiftool(args, workDir) {
  return execFileSync(EXIFTOOL, ["-config", "", "-charset", "filename=utf8", "-@", "-"], {
    cwd: workDir,
    env: toolEnvironment(),
    input: `${args.join("\n")}\n`,
    maxBuffer: 64 * 1024 * 1024,
    windowsHide: true,
  }).toString("utf8");
}

/** Copies a file to a plain ASCII name in the work folder, so no tool has to open a name it may not read. */
function plainCopy(path, workDir) {
  const copy = join(workDir, `check-${process.pid}-${Date.now()}-${Math.floor(Math.random() * 1e6)}${extname(path).toLowerCase()}`);
  copyFileSync(path, copy);
  return copy;
}

/** Every tag ExifTool reads in a file, as `Group1:Name` -> value. */
export function readTags(path, workDir, extra = []) {
  const copy = plainCopy(path, workDir);
  try {
    const output = exiftool(["-j", "-a", "-G1", "-struct", "-api", "LargeFileSupport=1", ...extra, copy], workDir);
    const [tags] = JSON.parse(output);
    delete tags.SourceFile;
    return tags;
  } finally {
    rmSync(copy, { force: true });
  }
}

/** Runs the bundled qpdf on a copy of `path`; returns its exit status and output. */
export function qpdf(path, args, workDir) {
  const copy = plainCopy(path, workDir);
  try {
    const stdout = execFileSync(QPDF, [...args, copy], { cwd: workDir, env: toolEnvironment(), maxBuffer: 64 * 1024 * 1024, windowsHide: true });
    return { status: 0, output: stdout.toString("utf8") };
  } catch (error) {
    return { status: error.status ?? -1, output: `${error.stdout ?? ""}${error.stderr ?? ""}` };
  } finally {
    rmSync(copy, { force: true });
  }
}

/** The tags whose values hold `needle`, as `Group1:Name`. */
export function tagsHolding(tags, needle) {
  return Object.entries(tags)
    .filter(([, value]) => JSON.stringify(value).includes(needle))
    .map(([key]) => key);
}

// ---------------------------------------------------------------------------------------------------
// Building the set
// ---------------------------------------------------------------------------------------------------

const VALUE_FILES = {
  title: "value-title.txt",
  author: "value-author.txt",
  subject: "value-subject.txt",
  keywords: "value-keywords.txt",
  description: "value-description.txt",
  comment: "value-comment.txt",
  copyright: "value-copyright.txt",
  software: "value-software.txt",
};

/** ExifTool arguments that plant the payload in a JPEG's EXIF, XMP, IPTC and comment. */
const JPEG_TAGS = [
  `-EXIF:ImageDescription<=${VALUE_FILES.description}`,
  `-EXIF:Artist<=${VALUE_FILES.author}`,
  `-EXIF:Copyright<=${VALUE_FILES.copyright}`,
  `-EXIF:Software<=${VALUE_FILES.software}`,
  `-EXIF:UserComment<=${VALUE_FILES.comment}`,
  `-EXIF:XPTitle<=${VALUE_FILES.title}`,
  `-EXIF:XPAuthor<=${VALUE_FILES.author}`,
  `-EXIF:XPComment<=${VALUE_FILES.comment}`,
  `-EXIF:XPSubject<=${VALUE_FILES.subject}`,
  `-EXIF:XPKeywords<=${VALUE_FILES.keywords}`,
  "-EXIF:Make=SynthCam",
  "-EXIF:Model=Model 7",
  "-EXIF:DateTimeOriginal=2026:01:02 03:04:05",
  "-GPS:GPSLatitude=12.3456",
  "-GPS:GPSLatitudeRef=N",
  "-GPS:GPSLongitude=45.6789",
  "-GPS:GPSLongitudeRef=W",
  `-XMP-dc:Title<=${VALUE_FILES.title}`,
  `-XMP-dc:Description<=${VALUE_FILES.description}`,
  `-XMP-dc:Creator<=${VALUE_FILES.author}`,
  `-XMP-dc:Rights<=${VALUE_FILES.copyright}`,
  `-XMP-dc:Subject<=${VALUE_FILES.keywords}`,
  `-XMP-xmp:CreatorTool<=${VALUE_FILES.software}`,
  "-XMP-photoshop:City=Lakeside",
  "-IPTC:CodedCharacterSet=UTF8",
  `-IPTC:Caption-Abstract<=${VALUE_FILES.description}`,
  "-IPTC:ObjectName=Harbour survey",
  "-IPTC:By-line=Alex Mercer",
  "-IPTC:Keywords=Northwind",
  "-IPTC:City=Lakeside",
  `-Comment<=${VALUE_FILES.comment}`,
];

const PNG_TAGS = [
  `-PNG:Title<=${VALUE_FILES.title}`,
  `-PNG:Author<=${VALUE_FILES.author}`,
  `-PNG:Description<=${VALUE_FILES.description}`,
  `-PNG:Comment<=${VALUE_FILES.comment}`,
  `-PNG:Copyright<=${VALUE_FILES.copyright}`,
  `-PNG:Software<=${VALUE_FILES.software}`,
  `-EXIF:Artist<=${VALUE_FILES.author}`,
  `-EXIF:ImageDescription<=${VALUE_FILES.description}`,
  `-XMP-dc:Title<=${VALUE_FILES.title}`,
  `-XMP-dc:Creator<=${VALUE_FILES.author}`,
];

const MP4_TAGS = [
  `-ItemList:Title<=${VALUE_FILES.title}`,
  `-ItemList:Artist<=${VALUE_FILES.author}`,
  `-ItemList:Comment<=${VALUE_FILES.comment}`,
  `-ItemList:Description<=${VALUE_FILES.description}`,
  `-XMP-dc:Title<=${VALUE_FILES.title}`,
  `-XMP-dc:Creator<=${VALUE_FILES.author}`,
];

/**
 * The fixtures: name on disk, kind, and how each is made. The PDF's name holds a right-to-left override
 * (shown by a naive renderer as "reportfdp.jpg"); the JPEG's name holds an apostrophe and an equals sign.
 */
export function fixtureList() {
  return [
    { key: "pdf", name: `report${RLO}gpj.pdf`, kind: "pdf", build: buildPdf },
    {
      key: "docx",
      name: "brief.docx",
      kind: "office",
      build: () =>
        officeFrom("word_sample.docx", {
          "docProps/core.xml": coreProperties(FULL_CORE),
          "docProps/app.xml": appProperties,
          "docProps/custom.xml": customProperties,
          "word/comments.xml": (xml) => replaceOnce(xml, 'w:author="Alex Mercer"', `w:author="${xmlAttribute(VALUES.author)}"`),
          "word/people.xml": (xml) => replaceOnce(xml, 'w15:author="Alex Mercer"', `w15:author="${xmlAttribute(VALUES.author)}"`),
        }),
    },
    {
      key: "tracked",
      name: "tracked.docx",
      kind: "office",
      // The tracked changes' author carries the payload too.
      build: () =>
        officeFrom("word_tracked.docx", {
          "docProps/core.xml": coreProperties([["dc:title", VALUES.title]]),
          "word/document.xml": (xml) => replaceEvery(xml, 'w:author="Alex Mercer"', `w:author="${xmlAttribute(VALUES.author)}"`),
          "word/people.xml": (xml) => replaceOnce(xml, 'w15:author="Alex Mercer"', `w15:author="${xmlAttribute(VALUES.author)}"`),
        }),
    },
    {
      key: "xlsx",
      name: "metrics.xlsx",
      kind: "office",
      build: () =>
        officeFrom("excel_sample.xlsx", {
          "docProps/core.xml": coreProperties(FULL_CORE),
          "docProps/app.xml": appProperties,
          "docProps/custom.xml": customProperties,
          "xl/comments1.xml": (xml) => replaceOnce(xml, "<author>Alex Mercer</author>", `<author>${xmlText(VALUES.author)}</author>`),
        }),
    },
    {
      key: "pptx",
      name: "briefing.pptx",
      kind: "office",
      build: () =>
        officeFrom("ppt_sample.pptx", {
          "docProps/core.xml": coreProperties(FULL_CORE),
          "docProps/app.xml": appProperties,
          "docProps/custom.xml": customProperties,
          "ppt/authors.xml": (xml) => replaceOnce(xml, 'name="Alex Mercer"', `name="${xmlAttribute(VALUES.author)}"`),
        }),
    },
    { key: "jpeg", name: "x'onerror=1.jpg", kind: "image", build: buildJpeg, plant: JPEG_TAGS },
    { key: "png", name: "photo.png", kind: "image", build: buildPng, plant: PNG_TAGS },
    { key: "mp4", name: "clip.mp4", kind: "video", build: buildMp4, plant: MP4_TAGS },
    { key: "wav", name: "voice.wav", kind: "audio", build: buildWav },
    { key: "mp3", name: "song.mp3", kind: "audio", build: buildMp3 },
  ];
}

/**
 * Builds every fixture into `<work>/files`, plants tags with ExifTool where the format needs it, and checks
 * with ExifTool (and qpdf for the PDF) that each file is readable and carries the payload. Returns the
 * manifest; throws when a fixture cannot be made as intended.
 */
export function buildFixtures(work) {
  const files = join(work, "files");
  const tools = join(work, "tools");
  mkdirSync(files, { recursive: true });
  mkdirSync(tools, { recursive: true });
  for (const [field, file] of Object.entries(VALUE_FILES)) writeFileSync(join(tools, file), VALUES[field], "utf8");

  const manifest = [];
  for (const fixture of fixtureList()) {
    // Made under a plain name in the tools folder, then moved to its real name.
    const staging = join(tools, `staging-${fixture.key}${extname(fixture.name)}`);
    writeFileSync(staging, fixture.build());
    if (fixture.plant) {
      const output = exiftool(["-m", "-overwrite_original", ...fixture.plant, staging], tools);
      if (!/1 image files updated/.test(output)) throw new Error(`${fixture.name}: ExifTool did not plant the tags: ${output.trim()}`);
    }
    const tags = readTags(staging, tools);
    const holding = tagsHolding(tags, PAYLOAD_TRACE);
    if (holding.length === 0) throw new Error(`${fixture.name}: no tag holds the payload; ExifTool read ${JSON.stringify(tags).slice(0, 400)}`);
    if (fixture.kind === "pdf") {
      const check = qpdf(staging, ["--check"], tools);
      if (check.status !== 0) throw new Error(`${fixture.name}: qpdf --check failed: ${check.output.trim()}`);
    }
    const path = join(files, fixture.name);
    renameSync(staging, path);
    manifest.push({ key: fixture.key, name: fixture.name, kind: fixture.kind, path, payloadTags: holding, sha256: sha256(path) });
  }
  writeFileSync(join(work, "manifest.json"), JSON.stringify(manifest, null, 2), "utf8");
  return manifest;
}
