// Downloads the M4 PDF corpus listed in scripts/labs/pdf-corpus-manifest.tsv into <dest>/corpus and
// checks every file against the SHA-256 in the manifest. The PDFs are third-party documents: keep the
// folder outside the repository and never commit them (see docs/M4_PDF_SPIKE.md).
//
// Usage: node scripts/labs/fetch-pdf-corpus.mjs <dest> [--sources a,b] [--verify-only]
//
// GitHub test sets are fetched file by file at pinned commits. The web-crawl files are read out of one
// public ZIP archive with HTTP range requests, so only the chosen members are transferred.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { crc32, inflateRawSync } from "node:zlib";

const SOURCES = {
  "cc-main-2021-31": {
    zip: "https://digitalcorpora.s3.amazonaws.com/corpora/files/CC-MAIN-2021-31-PDF-UNTRUNCATED/zipfiles/0000-0999/0000.zip",
  },
  pdf20examples: { repo: "pdf-association/pdf20examples", commit: "c20f2c17bfcc4baab7cfe62e70fae64caf14d5fa", prefix: "" },
  "pdfassoc-pdf-differences": {
    repo: "pdf-association/pdf-differences",
    commit: "907fe96e52b73e491489eee545c47b119bf9989b",
    prefix: "",
  },
  "pdfassoc-safedocs": { repo: "pdf-association/safedocs", commit: "68f730ab8c39204844112c499c5707b79878533b", prefix: "" },
  pdfjs: { repo: "mozilla/pdf.js", commit: "db3f07cae6081bfbb5d01e57a539e11fe4286776", prefix: "test/pdfs/" },
  "py-pdf-sample-files": { repo: "py-pdf/sample-files", commit: "ef81aaf7595f8662f063375a9cd5cb6671ffb295", prefix: "" },
  tika: {
    repo: "apache/tika",
    commit: "09d7d2293c23e5d76bf7497e036081fbba6d8ba2",
    prefix: "tika-parsers/tika-parsers-standard/tika-parsers-standard-modules/tika-parser-pdf-module/src/test/resources/test-documents/",
  },
  verapdf: { repo: "veraPDF/veraPDF-corpus", commit: "bb75f4f0073d9350dfd058c0162a367e6fadf25e", prefix: "" },
};

const args = process.argv.slice(2);
const dest = args.find((a) => !a.startsWith("--"));
if (!dest) {
  console.error("usage: node scripts/labs/fetch-pdf-corpus.mjs <dest> [--sources a,b] [--verify-only]");
  process.exit(2);
}
const sourcesArg = args.indexOf("--sources") >= 0 ? args[args.indexOf("--sources") + 1] : undefined;
const only = sourcesArg ? new Set(sourcesArg.split(",")) : undefined;
const verifyOnly = args.includes("--verify-only");

const manifestPath = join(dirname(fileURLToPath(import.meta.url)), "pdf-corpus-manifest.tsv");
const rows = readFileSync(manifestPath, "utf8")
  .split(/\r?\n/)
  .slice(1)
  .filter(Boolean)
  .map((line) => {
    const [source, path, bytes, sha256] = line.split("\t");
    return { source, path, bytes: Number(bytes), sha256 };
  })
  .filter((row) => !only || only.has(row.source));

const sha256 = (data) => createHash("sha256").update(data).digest("hex");
const target = (row) => join(dest, "corpus", row.source, ...row.path.split("/"));
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function get(url, headers = {}, expectStatus = 200) {
  for (let attempt = 1; ; attempt++) {
    try {
      const response = await fetch(url, { headers });
      if (response.status !== expectStatus) throw new Error(`HTTP ${response.status}`);
      return Buffer.from(await response.arrayBuffer());
    } catch (error) {
      if (attempt >= 4) throw new Error(`${url}: ${error.message}`, { cause: error });
      await sleep(1500 * attempt);
    }
  }
}

// Reads a remote ZIP's central directory with range requests. ZIP64 archives are not handled.
async function zipDirectory(url) {
  const head = await fetch(url, { method: "HEAD" });
  const total = Number(head.headers.get("content-length"));
  if (!total) throw new Error(`${url}: no content length`);
  const range = (start, end) => get(url, { Range: `bytes=${start}-${end}` }, 206);
  const tail = await range(Math.max(0, total - 65557), total - 1);
  const end = tail.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  if (end < 0) throw new Error(`${url}: end of central directory not found`);
  const size = tail.readUInt32LE(end + 12);
  const offset = tail.readUInt32LE(end + 16);
  if (offset === 0xffffffff) throw new Error(`${url}: ZIP64 archives are not handled`);
  const cd = await range(offset, offset + size - 1);
  const members = new Map();
  for (let p = 0; p + 46 <= cd.length && cd.readUInt32LE(p) === 0x02014b50; ) {
    const nameLength = cd.readUInt16LE(p + 28);
    const name = cd.toString("utf8", p + 46, p + 46 + nameLength);
    members.set(name.split("/").pop(), {
      method: cd.readUInt16LE(p + 10),
      crc: cd.readUInt32LE(p + 16),
      compressed: cd.readUInt32LE(p + 20),
      size: cd.readUInt32LE(p + 24),
      local: cd.readUInt32LE(p + 42),
    });
    p += 46 + nameLength + cd.readUInt16LE(p + 30) + cd.readUInt16LE(p + 32);
  }
  return { members, range };
}

async function zipMember(zip, name) {
  const member = zip.members.get(name);
  if (!member) throw new Error(`${name}: not in the archive`);
  const header = await zip.range(member.local, member.local + 29);
  if (header.readUInt32LE(0) !== 0x04034b50) throw new Error(`${name}: bad local header`);
  const start = member.local + 30 + header.readUInt16LE(26) + header.readUInt16LE(28);
  const data = member.compressed ? await zip.range(start, start + member.compressed - 1) : Buffer.alloc(0);
  let body;
  if (member.method === 0) body = data;
  else if (member.method === 8) body = inflateRawSync(data);
  else throw new Error(`${name}: unsupported compression method ${member.method}`);
  if (body.length !== member.size || crc32(body) !== member.crc) throw new Error(`${name}: CRC or size mismatch`);
  return body;
}

const zips = new Map();
let fetched = 0;
let present = 0;
const problems = [];
for (const row of rows) {
  const file = target(row);
  if (existsSync(file) && sha256(readFileSync(file)) === row.sha256) {
    present++;
    continue;
  }
  if (verifyOnly) {
    problems.push(`${row.source}/${row.path}: ${existsSync(file) ? "SHA-256 differs" : "missing"}`);
    continue;
  }
  const source = SOURCES[row.source];
  try {
    let body;
    if (!source) throw new Error("unknown source");
    if (source.zip) {
      if (!zips.has(source.zip)) zips.set(source.zip, await zipDirectory(source.zip));
      body = await zipMember(zips.get(source.zip), row.path);
    } else {
      const path = (source.prefix + row.path).split("/").map(encodeURIComponent).join("/");
      body = await get(`https://raw.githubusercontent.com/${source.repo}/${source.commit}/${path}`);
      await sleep(100);
    }
    if (sha256(body) !== row.sha256) throw new Error("SHA-256 differs from the manifest");
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, body);
    fetched++;
  } catch (error) {
    problems.push(`${row.source}/${row.path}: ${error.message}`);
  }
}
console.log(`${rows.length} files in the manifest: ${present} already present, ${fetched} downloaded, ${problems.length} problems`);
for (const problem of problems) console.log(`  ${problem}`);
process.exit(problems.length ? 1 : 0);
