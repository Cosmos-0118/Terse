// Optional local helper: builds an adblock-rust `resources.json` from a local uBlock Origin
// checkout (`$redirect` surrogates and `##+js()` scriptlets).
//
// NOTE: uBlock Origin is licensed under GPL-3.0. Do NOT commit the generated `resources.json`
// into this MPL-2.0 repository. By default, Terse uses built-in MPL-2.0 no-op surrogates and
// downloads Brave's MPL-2.0 `resources.json` on demand. Advanced users who want local uBO
// scriptlets can generate a file into `%LOCALAPPDATA%\terse\Terse\data\adblock\resources.json`:
//
//   git clone --depth 1 https://github.com/gorhill/uBlock.git <ubo-dir>
//   node tools/gen_resources.mjs <ubo-dir> "%LOCALAPPDATA%\terse\Terse\data\adblock\resources.json"

import { readFileSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const [ubo, out] = process.argv.slice(2);
if (!ubo || !out) {
    console.error('usage: node gen_resources.mjs <ubo-dir> <out.json>');
    process.exit(2);
}
const root = resolve(ubo);
const load = p => import(pathToFileURL(join(root, p)).href);

// Bit 0: `requiresTrust` (cookie/localStorage writers etc.). Terse's lists are untrusted.
const TRUSTED = 1;
const MIME = {
    js: 'application/javascript', gif: 'image/gif', png: 'image/png', css: 'text/css',
    html: 'text/html', json: 'application/json', txt: 'text/plain', xml: 'text/xml',
    mp3: 'audio/mp3', mp4: 'video/mp4',
};
const b64 = buf => Buffer.from(buf).toString('base64');
const asList = v => (v === undefined ? [] : Array.isArray(v) ? v : [v]);

const resources = [];
const taken = new Set();
const push = r => {
    for (const n of [r.name, ...(r.aliases ?? [])]) {
        if (taken.has(n)) return false;
    }
    [r.name, ...(r.aliases ?? [])].forEach(n => taken.add(n));
    resources.push(r);
    return true;
};

// Scriptlets first: when a name is both a scriptlet and a redirect file, the scriptlet wins.
const { builtinScriptlets } = await load('src/js/resources/scriptlets.js');
let skipped = 0;
for (const d of builtinScriptlets) {
    if (d.world === 'ISOLATED') { skipped++; continue; }
    const isFn = d.name.endsWith('.fn');
    push({
        name: d.name,
        aliases: asList(d.aliases),
        kind: { mime: isFn ? 'fn/javascript' : 'application/javascript' },
        content: b64(d.fn.toString()),
        dependencies: asList(d.dependencies),
        ...(d.requiresTrust ? { permission: TRUSTED } : {}),
    });
}

const { default: redirects } = await load('src/js/redirect-resources.js');
for (const [name, props] of redirects) {
    if (props.params) continue; // needs URL parameters (click2load.html)
    const ext = name.includes('.') ? name.split('.').pop() : 'txt';
    const mime = MIME[ext];
    if (!mime) { console.warn('no mime for', name); continue; }
    const body = readFileSync(join(root, 'src/web_accessible_resources', name));
    const ok = push({
        name,
        aliases: asList(props.alias),
        kind: { mime },
        content: b64(body),
        ...(props.requiresTrust ? { permission: TRUSTED } : {}),
    });
    if (!ok) console.warn('name clash, skipped redirect', name);
}

writeFileSync(out, JSON.stringify(resources));
console.log(`${resources.length} resources (${skipped} isolated-world scriptlets skipped) -> ${out}`);
