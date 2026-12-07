// Generates THIRD-PARTY-LICENSES.txt: the licence of every Rust crate and npm package compiled into
// MetaForge, with the licence texts their packages ship.
//
//   node scripts/gen-licences.mjs           writes the file
//   node scripts/gen-licences.mjs --check   fails if the file differs from what it would write (CI)
//
// Rust: the crates `cargo metadata` resolves from src-tauri/Cargo.lock for x86_64-pc-windows-msvc, reached
// from the metaforge package through normal and build dependencies (dev-dependencies are not shipped).
// npm: the packages package-lock.json does not mark as development-only, plus the development packages
// whose output is part of the built interface (SHIPPED_DEV_PACKAGES).
// A package's licence texts are the licence, copying and notice files at the top of its folder (or in a
// LICENSES folder). A crate that ships none takes the texts of a crate from the same repository or project
// (BORROWED_TEXTS) or the licence file of its repository, copied here (COPIED_TEXTS); any other package
// that ships none stops the script, so that a new one is looked at. A crate that links code from elsewhere
// into the program also lists that code's licence (LINKED_TEXTS).

import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const output = join(root, 'THIRD-PARTY-LICENSES.txt');
const target = 'x86_64-pc-windows-msvc';
// Development packages whose output ships: Tailwind's base styles and the animation utilities are
// compiled into the interface's CSS, and Vite adds its module-preload helper to the interface's script.
const SHIPPED_DEV_PACKAGES = ['tailwindcss', 'tw-animate-css', 'vite'];
const LICENCE_FILE = /^(licen[cs]e|copying|copyright|notice|unlicense)([-._ ].*)?$/i;
const WIDTH = 100;
// A byte-order mark at the start of a licence file (written as a code point to keep this file ASCII).
const BOM_AT_START = new RegExp(`^${String.fromCharCode(0xfeff)}`);

// Crates that ship no licence text, and the crate here whose texts are theirs.
const BORROWED_TEXTS = new Map([
  ['alloc-stdlib', 'alloc-no-stdlib'], // both are published from github.com/dropbox/rust-alloc-no-stdlib
  ['selectors', 'cssparser'], // both Servo crates under MPL-2.0, whose text names no copyright holder
  ['tauri-plugin', 'tauri'], // both are published from github.com/tauri-apps/tauri
]);
// The licence file of the repository the webview2-com crates are published from; the crates ship none. The
// source given is the file at the commit each crate version was published from (its .cargo_vcs_info.json).
const WEBVIEW2_RS_LICENCE = {
  repository: 'https://github.com/wravery/webview2-rs',
  file: 'LICENSE',
  text: [
    'MIT License',
    '',
    'Copyright (c) 2021 Bill Avery',
    '',
    'Permission is hereby granted, free of charge, to any person obtaining a copy',
    'of this software and associated documentation files (the "Software"), to deal',
    'in the Software without restriction, including without limitation the rights',
    'to use, copy, modify, merge, publish, distribute, sublicense, and/or sell',
    'copies of the Software, and to permit persons to whom the Software is',
    'furnished to do so, subject to the following conditions:',
    '',
    'The above copyright notice and this permission notice shall be included in all',
    'copies or substantial portions of the Software.',
    '',
    'THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR',
    'IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,',
    'FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE',
    'AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER',
    'LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,',
    'OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE',
    'SOFTWARE.',
  ].join('\n'),
};
const COPIED_TEXTS = new Map([
  ['webview2-com', WEBVIEW2_RS_LICENCE],
  ['webview2-com-macros', WEBVIEW2_RS_LICENCE],
  ['webview2-com-sys', WEBVIEW2_RS_LICENCE],
]);
// Code a crate links into the program besides its own, and that code's licence. webview2-com-sys links
// Microsoft's WebView2 loader (WebView2LoaderStatic.lib from the Microsoft.Web.WebView2 NuGet package,
// whose LICENSE.txt is copied here). Checked for the crate version given: another version stops the script,
// so that what it links is looked at again.
const LINKED_TEXTS = new Map([
  [
    'webview2-com-sys',
    {
      version: '0.39.1',
      licence: 'the WebView2 loader it links in is under the licence of the Microsoft.Web.WebView2 1.0.3800.47 NuGet package',
      source:
        'LICENSE.txt of the Microsoft.Web.WebView2 1.0.3800.47 NuGet package, ' +
        'https://www.nuget.org/packages/Microsoft.Web.WebView2/1.0.3800.47/License',
      text: [
        'Copyright (C) Microsoft Corporation. All rights reserved.',
        '',
        'Redistribution and use in source and binary forms, with or without',
        'modification, are permitted provided that the following conditions are',
        'met:',
        '',
        '   * Redistributions of source code must retain the above copyright',
        'notice, this list of conditions and the following disclaimer.',
        '   * Redistributions in binary form must reproduce the above',
        'copyright notice, this list of conditions and the following disclaimer',
        'in the documentation and/or other materials provided with the',
        'distribution.',
        '   * The name of Microsoft Corporation, or the names of its contributors',
        'may not be used to endorse or promote products derived from this',
        'software without specific prior written permission.',
        '',
        'THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS',
        '"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT',
        'LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR',
        'A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT',
        'OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,',
        'SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT',
        'LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,',
        'DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY',
        'THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT',
        '(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE',
        'OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.',
      ].join('\n'),
    },
  ],
]);

// The commit a crate version was published from, as `cargo package` records it in .cargo_vcs_info.json.
function publishedCommit(pkg) {
  const file = join(pkg.folder, '.cargo_vcs_info.json');
  const sha = existsSync(file) ? JSON.parse(readFileSync(file, 'utf8')).git?.sha1 : undefined;
  if (!/^[0-9a-f]{40}$/.test(sha ?? '')) {
    throw new Error(`${pkg.name} ${pkg.version} records no commit in .cargo_vcs_info.json: check COPIED_TEXTS`);
  }
  return sha;
}

function licenceFiles(folder) {
  const pick = (dir) =>
    existsSync(dir)
      ? readdirSync(dir)
          .filter((name) => LICENCE_FILE.test(name) && statSync(join(dir, name)).isFile())
          .sort()
          .map((name) => join(dir, name))
      : [];
  const top = pick(folder);
  if (top.length) return top;
  for (const sub of ['LICENSES', 'licenses', 'LICENCES', 'licences']) {
    const dir = join(folder, sub);
    if (existsSync(dir) && statSync(dir).isDirectory()) {
      const files = readdirSync(dir)
        .filter((name) => statSync(join(dir, name)).isFile())
        .sort()
        .map((name) => join(dir, name));
      if (files.length) return files;
    }
  }
  return [];
}

function normalise(text) {
  return text
    .replace(BOM_AT_START, '')
    .replace(/\r\n?/g, '\n')
    .split('\n')
    .map((line) => line.replace(/[ \t]+$/, ''))
    .join('\n')
    .replace(/^\n+|\n+$/g, '');
}

function rustCrates() {
  const metadata = JSON.parse(
    execFileSync(
      'cargo',
      ['metadata', '--format-version', '1', '--locked', '--filter-platform', target, '--manifest-path', join(root, 'src-tauri', 'Cargo.toml')],
      { encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 },
    ),
  );
  const packages = new Map(metadata.packages.map((p) => [p.id, p]));
  const nodes = new Map(metadata.resolve.nodes.map((n) => [n.id, n]));
  const rootId = metadata.resolve.root;
  const seen = new Set([rootId]);
  const queue = [rootId];
  while (queue.length) {
    const node = nodes.get(queue.shift());
    for (const dep of node.deps) {
      const shipped = dep.dep_kinds.some((kind) => kind.kind !== 'dev');
      if (shipped && !seen.has(dep.pkg)) {
        seen.add(dep.pkg);
        queue.push(dep.pkg);
      }
    }
  }
  seen.delete(rootId);
  return [...seen].map((id) => {
    const p = packages.get(id);
    const folder = dirname(p.manifest_path);
    const files = licenceFiles(folder);
    if (p.license_file) {
      const declared = join(folder, p.license_file);
      if (existsSync(declared) && !files.includes(declared)) files.push(declared);
    }
    return {
      name: p.name,
      version: p.version,
      licence: p.license || (p.license_file ? `see ${p.license_file}` : 'not declared'),
      repository: p.repository || '',
      folder,
      files,
    };
  });
}

// A package.json `repository` (a URL, an object with one, or a host shorthand) as a web address.
function repositoryUrl(repository) {
  let url = typeof repository === 'string' ? repository : repository?.url;
  if (!url) return '';
  url = url
    .replace(/^git\+/, '')
    .replace(/^git:\/\//, 'https://')
    .replace(/^ssh:\/\/git@/, 'https://')
    .replace(/^git@github\.com:/, 'https://github.com/')
    .replace(/\.git$/, '');
  if (url.startsWith('github:')) return `https://github.com/${url.slice('github:'.length)}`;
  if (/^[\w.-]+\/[\w.-]+$/.test(url)) return `https://github.com/${url}`;
  return url;
}

function npmPackages() {
  const lock = JSON.parse(readFileSync(join(root, 'package-lock.json'), 'utf8'));
  const names = new Set();
  for (const [path, entry] of Object.entries(lock.packages)) {
    if (path && !entry.dev && path.startsWith('node_modules/')) names.add(path);
  }
  for (const name of SHIPPED_DEV_PACKAGES) {
    if (!lock.packages[`node_modules/${name}`]) throw new Error(`package-lock.json has no ${name}`);
    names.add(`node_modules/${name}`);
  }
  return [...names].map((path) => {
    const entry = lock.packages[path];
    const folder = join(root, path);
    if (!existsSync(folder)) throw new Error(`${path} is not installed; run npm ci first`);
    const manifest = JSON.parse(readFileSync(join(folder, 'package.json'), 'utf8'));
    return {
      name: path.slice('node_modules/'.length).replace(/\/node_modules\//g, ' > '),
      version: entry.version,
      licence: entry.license || manifest.license || 'not declared',
      repository: repositoryUrl(manifest.repository),
      folder,
      files: licenceFiles(folder),
    };
  });
}

// By name, then version (numbers compared as numbers). Plain character order, not a locale's, so that
// every machine writes the same file.
function byName(a, b) {
  if (a.name !== b.name) return a.name < b.name ? -1 : 1;
  const x = a.version.split(/[.+-]/);
  const y = b.version.split(/[.+-]/);
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const p = x[i] ?? '';
    const q = y[i] ?? '';
    if (p === q) continue;
    if (/^\d+$/.test(p) && /^\d+$/.test(q)) return Number(p) - Number(q);
    return p < q ? -1 : 1;
  }
  return 0;
}

// Wraps `text` at WIDTH, keeping its leading spaces on the first line and starting the others with `indent`.
function wrap(text, indent) {
  const lead = /^ */.exec(text)[0];
  const lines = [];
  let line = '';
  for (const word of text.slice(lead.length).split(' ')) {
    if (line && (lines.length ? line : lead + line).length + 1 + word.length > WIDTH) {
      lines.push(lines.length ? line : lead + line);
      line = indent + word;
    } else {
      line = line ? `${line} ${word}` : word;
    }
  }
  if (line) lines.push(lines.length ? line : lead + line);
  return lines.join('\n');
}

function build() {
  const crates = rustCrates().sort(byName);
  const npm = npmPackages().sort(byName);
  const texts = new Map(); // normalised text -> { number, users: [] }
  const read = (pkg) =>
    pkg.files.map((file) => ({ text: normalise(readFileSync(file, 'utf8')), from: relative(pkg.folder, file).replace(/\\/g, '/') }));
  const textsOf = (pkg, kind) => {
    if (pkg.files.length) return read(pkg);
    const lender = kind === 'crate' && crates.find((c) => c.name === BORROWED_TEXTS.get(pkg.name) && c.files.length);
    if (lender) return read(lender).map(({ text, from }) => ({ text, from: `${from} of ${lender.name} ${lender.version}` }));
    const copied = kind === 'crate' && COPIED_TEXTS.get(pkg.name);
    if (copied) {
      return [{ text: normalise(copied.text), from: `${copied.repository}/blob/${publishedCommit(pkg)}/${copied.file}` }];
    }
    throw new Error(
      `${pkg.name} ${pkg.version} ships no licence text: add it to BORROWED_TEXTS or COPIED_TEXTS in scripts/gen-licences.mjs`,
    );
  };
  let withoutTexts = 0;
  const describe = (pkg, kind) => {
    if (!pkg.files.length) withoutTexts += 1;
    const linked = kind === 'crate' && LINKED_TEXTS.get(pkg.name);
    if (linked && linked.version !== pkg.version) {
      throw new Error(
        `${pkg.name} is now ${pkg.version}: check what it links into the program and update LINKED_TEXTS in ` +
          `scripts/gen-licences.mjs (checked for ${linked.version})`,
      );
    }
    const all = textsOf(pkg, kind);
    if (linked) all.push({ text: normalise(linked.text), from: linked.source });
    const numbers = [];
    for (const { text, from } of all) {
      if (!text) continue;
      if (!texts.has(text)) texts.set(text, { number: texts.size + 1, users: [] });
      const entry = texts.get(text);
      entry.users.push(`${pkg.name} ${pkg.version} (${from})`);
      numbers.push(`[${entry.number}]`);
    }
    if (!numbers.length) throw new Error(`${pkg.name} ${pkg.version}: its licence files are empty`);
    const source = pkg.repository ? `; source ${pkg.repository}` : '';
    const licence = linked ? `${pkg.licence}; ${linked.licence}` : pkg.licence;
    return wrap(`  ${pkg.name} ${pkg.version} (${kind}): ${licence}; texts ${numbers.join(' ')}${source}`, '      ');
  };
  const crateLines = crates.map((c) => describe(c, 'crate'));
  const npmLines = npm.map((p) => describe(p, 'npm'));

  const out = [];
  out.push('MetaForge: licences of the Rust crates and npm packages compiled into it');
  out.push('='.repeat(72));
  out.push('');
  out.push(
    wrap(
      'Generated by scripts/gen-licences.mjs; do not edit by hand. Rust crates: those src-tauri/Cargo.lock ' +
        `resolves for ${target}, reached from MetaForge through normal and build dependencies. npm packages: ` +
        'those package-lock.json does not mark as development-only, and ' +
        `${SHIPPED_DEV_PACKAGES.join(', ')}, whose output is part of the built interface. webview2-com-sys ` +
        "also links Microsoft's WebView2 loader into MetaForge; the loader's licence is listed with that crate. The programs " +
        'installed beside MetaForge (ExifTool, Perl, qpdf and the libraries qpdf uses) and the fonts are ' +
        'described in THIRD-PARTY-NOTICES. The source code of each package is available from the repository ' +
        'named with it, and from crates.io or the npm registry under its name and version.',
      '',
    ),
  );
  out.push('');
  out.push(
    wrap(
      `${crates.length} Rust crates and ${npm.length} npm packages; ${texts.size} distinct licence texts. ` +
        `${withoutTexts} crates ship no licence text: they show the texts of a crate published from the same ` +
        "repository or project, or their repository's licence file.",
      '',
    ),
  );
  out.push('');
  out.push('Packages');
  out.push('-'.repeat(8));
  out.push(...crateLines, ...npmLines);
  out.push('');
  out.push('Licence texts');
  out.push('-'.repeat(13));
  for (const [text, entry] of texts) {
    out.push('');
    out.push('='.repeat(WIDTH));
    out.push(wrap(`[${entry.number}] ${entry.users.join(', ')}`, '    '));
    out.push('-'.repeat(WIDTH));
    out.push(text);
  }
  out.push('');
  return out.join('\n');
}

const generated = build();
if (process.argv.includes('--check')) {
  const current = existsSync(output) ? readFileSync(output, 'utf8').replace(/\r\n/g, '\n') : '';
  if (current !== generated) {
    console.error('THIRD-PARTY-LICENSES.txt is out of date: run node scripts/gen-licences.mjs and commit it.');
    process.exit(1);
  }
  console.log('THIRD-PARTY-LICENSES.txt is up to date.');
} else {
  writeFileSync(output, generated);
  console.log(`Wrote ${relative(root, output)} (${(Buffer.byteLength(generated) / 1024).toFixed(0)} KB).`);
}
