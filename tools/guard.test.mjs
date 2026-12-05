// Behavioural tests for assets/filters/guard.js (the glass-pane / click-hijack zapper).
// Run with `node --test tools/guard.test.mjs` (also driven by `cargo test`, see
// src/engine/webview/guards.rs). Set GUARD_JS to test another copy of the script.
//
// The guard runs against a tiny fake DOM: just enough layout (rects, computed style, z-order
// hit-testing) for its heuristics, with no browser or npm dependency.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const GUARD = process.env.GUARD_JS || path.join(here, '..', 'assets', 'filters', 'guard.js');
const SOURCE = fs.readFileSync(GUARD, 'utf8').replace('__TELEMETRY__', 'false');

const VW = 1920, VH = 1080;
const DEFAULT_CSS = {
    position: 'static', pointerEvents: 'auto', opacity: '1', backgroundColor: 'rgba(0, 0, 0, 0)',
    backgroundImage: 'none', display: 'block', visibility: 'visible', zIndex: 'auto', cursor: 'auto',
};

class Text {
    constructor(value) { this.nodeType = 3; this.nodeValue = value; this.nextSibling = null; }
}

class El {
    constructor(tag, { attrs = {}, css = {}, rect = [0, 0, 0, 0], text = '', cls = '' } = {}) {
        this.nodeType = 1;
        this.tagName = tag.toUpperCase();
        this.attrs = attrs;
        this.css = { ...DEFAULT_CSS, ...css };
        this.overrides = {};
        this.rect = rect; // [left, top, width, height]
        this.className = cls;
        this.id = '';
        this.parentElement = null;
        this.children = [];
        this.childNodes = text ? [new Text(text)] : [];
        this.isConnected = true;
        this.clicks = 0;
        this.style = { setProperty: (k, v) => { this.overrides[k] = v; }, removeProperty: (k) => { delete this.overrides[k]; } };
    }
    add(...kids) {
        for (const k of kids) {
            k.parentElement = this;
            this.children.push(k);
            this.childNodes.push(k);
        }
        this.childNodes.forEach((n, i, a) => { n.nextSibling = a[i + 1] || null; });
        return this;
    }
    get firstChild() { return this.childNodes[0] || null; }
    get childElementCount() { return this.children.length; }
    get href() { return this.attrs.href || ''; }
    getAttribute(k) { return k in this.attrs ? this.attrs[k] : null; }
    hasAttribute(k) { return k in this.attrs; }
    setAttribute(k, v) { this.attrs[k] = String(v); }
    getBoundingClientRect() {
        const [left, top, width, height] = this.rect;
        return { left, top, width, height, right: left + width, bottom: top + height };
    }
    descendants() { return this.children.flatMap((c) => [c, ...c.descendants()]); }
    querySelectorAll() { return this.descendants(); } // the guard only ever asks for '*' or 'iframe'
    contains(o) { for (let n = o; n; n = n.parentElement) { if (n === this) { return true; } } return false; }
    // Stands in for the guard's CONTROLS selector: links, buttons, form fields, editable regions.
    closest() {
        for (let n = this; n; n = n.parentElement) {
            const t = n.tagName;
            if ((t === 'A' && n.hasAttribute('href')) || ['BUTTON', 'INPUT', 'TEXTAREA', 'SELECT'].includes(t) ||
                (n.attrs.contenteditable !== undefined && n.attrs.contenteditable !== 'false')) { return n; }
        }
        return null;
    }
    focus() { this.doc.activeElement = this; }
    click() { this.clicks++; }
    addEventListener() { }
}

function computed(el) {
    const cs = { ...el.css };
    if (el.overrides.display) { cs.display = el.overrides.display; }
    if (el.overrides['pointer-events']) { cs.pointerEvents = el.overrides['pointer-events']; }
    return cs;
}

// Builds a page: `build(body)` fills the body; returns helpers to drive the guard.
function load(build, { hostname = 'example.test' } = {}) {
    const body = new El('body', { rect: [0, 0, VW, VH] });
    const html = new El('html', { rect: [0, 0, VW, VH] }).add(body);
    const posted = [];
    const listeners = {};
    const wvListeners = [];
    const observers = [];
    const doc = {
        contentType: 'text/html', readyState: 'complete', visibilityState: 'visible',
        body, documentElement: html, activeElement: body,
        addEventListener() { }, 
        elementsFromPoint(x, y) { return stack(x, y); },
        elementFromPoint(x, y) { return stack(x, y)[0] || null; },
    };
    const all = () => [html, ...html.descendants()];
    const hidden = (el) => { for (let n = el; n; n = n.parentElement) { if (computed(n).display === 'none') { return true; } } return false; };
    // Topmost first: highest z-index, then latest in document order. Hit-testing skips display:none
    // elements, so a zapped overlay no longer covers what is underneath.
    function stack(x, y) {
        const z = (e) => { const v = parseInt(computed(e).zIndex, 10); return Number.isNaN(v) ? 0 : v; };
        return all().map((e, i) => ({ e, i }))
            .filter(({ e }) => !hidden(e) && computed(e).pointerEvents !== 'none' &&
                x >= e.rect[0] && x < e.rect[0] + e.rect[2] && y >= e.rect[1] && y < e.rect[1] + e.rect[3])
            .sort((a, b) => z(b.e) - z(a.e) || b.i - a.i)
            .map(({ e }) => e);
    }
    const sandbox = {
        location: { protocol: 'https:', hostname, href: `https://${hostname}/` },
        document: doc, innerWidth: VW, innerHeight: VH, URL, JSON, Date, Math, setTimeout,
        history: { pushState() { } },
        MouseEvent: class { constructor(type, init) { this.type = type; Object.assign(this, init); } },
        MutationObserver: class { constructor(fn) { observers.push(fn); } observe() { } },
        getComputedStyle: computed,
        addEventListener(type, fn) { (listeners[type] = listeners[type] || []).push(fn); },
        chrome: { webview: { postMessage: (m) => posted.push(JSON.parse(m)), addEventListener: (_t, fn) => wvListeners.push(fn) } },
    };
    sandbox.window = sandbox;
    sandbox.top = sandbox;
    all().forEach((e) => { e.doc = doc; });
    build(body);
    all().forEach((e) => { e.doc = doc; });
    vm.createContext(sandbox);
    vm.runInContext(SOURCE, sandbox);

    // Dispatches a trusted pointer/mouse event to the guard's capture listeners.
    function fire(type, target, x, y) {
        const ev = { type, target, clientX: x, clientY: y, isTrusted: true, stopped: false, prevented: false,
            stopImmediatePropagation() { this.stopped = true; }, preventDefault() { this.prevented = true; } };
        for (const fn of listeners[type] || []) { if (!ev.stopped) { fn(ev); } }
        return ev;
    }
    // Reports `node` to the guard's MutationObserver as an element the page added after load.
    const insert = (parent, node) => {
        parent.add(node);
        node.doc = doc;
        for (const fn of observers) { fn([{ addedNodes: [node] }]); }
    };
    return { body, doc, posted, fire, stack, insert };
}

// ---- Scenario builders -----------------------------------------------------------------

// The structure from https://www.querycraft.xyz/sandbox: a transparent, full-size
// `absolute inset-0` host wrapping a CodeMirror 6 editor.
function codeMirrorPage(body) {
    const shell = new El('div', { cls: 'qc-sandbox-editor-shell relative overflow-hidden rounded-xl', css: { position: 'relative' }, rect: [249, 134, 1646, 791] });
    const host = new El('div', { cls: 'absolute inset-0', css: { position: 'absolute' }, rect: [249, 134, 1646, 791] });
    const editor = new El('div', { cls: 'cm-editor cm-focused', rect: [249, 134, 1646, 791] });
    const scroller = new El('div', { cls: 'cm-scroller', rect: [249, 134, 1646, 791] });
    const content = new El('div', { cls: 'cm-content', attrs: { contenteditable: 'true', role: 'textbox' }, rect: [300, 150, 1500, 760] });
    // An empty document: a single blank line, so the editor has no visible text of its own.
    const line = new El('div', { cls: 'cm-line', rect: [300, 150, 1500, 20] });
    body.add(shell.add(host.add(editor.add(scroller.add(content.add(line))))));
    return { host, content };
}

test('CodeMirror-style editor host is not zapped and keeps focus', () => {
    let host, content;
    const page = load((body) => { ({ host, content } = codeMirrorPage(body)); });
    content.focus();
    assert.equal(page.doc.activeElement, content);

    const down = page.fire('pointerdown', content, 513, 209);
    const up = page.fire('pointerup', content, 513, 209);
    const click = page.fire('click', content, 513, 209);

    assert.equal(host.overrides.display, undefined, 'host must not be hidden');
    assert.equal(host.__zapped, undefined);
    assert.ok(!down.stopped && !down.prevented, 'pointerdown must reach the page');
    assert.ok(!up.stopped && !click.stopped, 'the click must not be swallowed or replayed');
    assert.equal(page.doc.activeElement, content, 'focus must stay in the editor');
    assert.equal(page.stack(513, 209)[0], content, 'editor must stay hit-testable');
    assert.ok(!page.posted.some((m) => m.t === 'ad'), 'no ad report');
    const report = page.posted.find((m) => m.t === 'click');
    assert.ok(report && report.o === false, 'click reported as a normal (non-glass) click');
});

test('a genuine empty full-viewport overlay is still zapped and the click replayed underneath', () => {
    let overlay, link;
    const page = load((body) => {
        const article = new El('main', { rect: [0, 0, VW, VH], text: 'Article text' });
        link = new El('a', { attrs: { href: 'https://news.example.org/story' }, rect: [400, 300, 300, 40], text: 'Read the story', css: { cursor: 'pointer' } });
        body.add(article.add(link));
        overlay = new El('div', { css: { position: 'fixed', zIndex: '2147483647' }, rect: [0, 0, VW, VH] });
        body.add(overlay); // no children, no text, transparent
    });
    assert.equal(page.stack(450, 320)[0], overlay, 'overlay covers the link before the click');

    const down = page.fire('pointerdown', overlay, 450, 320);
    assert.equal(overlay.overrides.display, 'none', 'overlay is hidden');
    assert.ok(down.stopped && down.prevented, 'the ad page never sees the click');
    assert.ok(page.posted.some((m) => m.t === 'ad'), 'the host is told an ad pane was zapped');
    const report = page.posted.find((m) => m.t === 'click');
    assert.equal(report.o, true);
    assert.equal(report.h, 'https://news.example.org/story', 'the link underneath is the intended target');

    page.fire('pointerup', overlay, 450, 320); // replays the click on what was underneath
    assert.equal(link.clicks, 1, 'click replayed on the real link');
});

test('an empty transparent host is still zapped when it wraps nothing editable', () => {
    let host, leaf;
    const page = load((body) => {
        host = new El('div', { css: { position: 'absolute' }, rect: [249, 134, 1646, 791] });
        leaf = new El('div', { rect: [249, 134, 1646, 791] }); // an empty child is still an empty pane
        body.add(host.add(leaf));
    });
    const down = page.fire('pointerdown', leaf, 513, 209);
    assert.equal(host.overrides.display, 'none');
    assert.ok(down.stopped);
});

// A floating, address-less frame that the page's own script fills in later: an ad card on an
// ordinary site, but Google's account / app-launcher card on Google's own pages.
const floatingFrame = () => new El('iframe', { css: { position: 'fixed', zIndex: '2000' }, rect: [1500, 60, 380, 500] });

test('a blank floating frame added by an ordinary page is held and zapped as an ad card', () => {
    const page = load(() => { });
    const frame = floatingFrame();
    page.insert(page.body, frame);
    assert.equal(frame.overrides.display, 'none');
    assert.equal(frame.attrs.src, 'about:blank');
    assert.ok(page.posted.some((m) => m.t === 'ad'));
});

test("Google's own account card (blank floating frame on a Google page) is left alone", () => {
    for (const hostname of ['www.google.com', 'myaccount.google.com', 'www.google.co.in']) {
        const page = load(() => { }, { hostname });
        const frame = floatingFrame();
        page.insert(page.body, frame);
        assert.equal(frame.overrides.display, undefined, `${hostname}: not hidden`);
        assert.equal(frame.overrides.visibility, undefined, `${hostname}: not held out of sight`);
        assert.equal(frame.attrs.src, undefined, `${hostname}: never navigated away`);
        assert.ok(!page.posted.some((m) => m.t === 'ad'), `${hostname}: no ad report`);
    }
});
