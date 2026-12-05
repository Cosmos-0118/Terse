// Cosmetic filtering bootstrap, injected at document start (top frame, or embedded frames when `D.f`).
// The host substitutes the per-page data object { h: hostname, g: genericHide, hide: [selectors], proc: [json rules] } for the placeholder on the `var D` line below (keep the placeholder token out of comments: only its first occurrence is replaced).
// Generic `##.class` / `###id` rules are resolved lazily by the host (two-stage, like Brave):
// the page reports the classes/ids it uses and the host answers with only the selectors that apply.
(function () {
    'use strict';
    var D = __DATA__;
    if ((window.top !== window) !== !!D.f || location.hostname !== D.h) { return; }

    var sheets = [];
    function addCss(css) {
        if (!css) { return; }
        try {
            var s = new CSSStyleSheet();
            s.replaceSync(css);
            sheets.push(s);
            document.adoptedStyleSheets = document.adoptedStyleSheets.concat(s);
        } catch (e) { /* adoptedStyleSheets unavailable */ }
    }
    // One rule per selector: an invalid selector only drops its own rule.
    function hideCss(list) {
        var out = '';
        for (var i = 0; i < list.length; i++) { out += list[i] + '{display:none!important}\n'; }
        return out;
    }
    addCss(hideCss(D.hide));

    // ---- procedural filters (subset of uBO: css-selector, has-text, upward, min-text-length, matches-path)
    var rules = [];
    for (var r = 0; r < D.proc.length; r++) {
        try { rules.push(JSON.parse(D.proc[r])); } catch (e) { /* skip */ }
    }
    function textMatcher(arg) {
        var m = /^\/(.+)\/([a-z]*)$/.exec(arg);
        if (m) { try { var re = new RegExp(m[1], m[2]); return function (t) { return re.test(t); }; } catch (e) { return null; } }
        return function (t) { return t.indexOf(arg) !== -1; };
    }
    function select(ops) {
        var set = null;
        for (var i = 0; i < ops.length; i++) {
            var o = ops[i], next = [], j, k, el;
            switch (o.type) {
                case 'css-selector':
                    if (set === null) { next = Array.prototype.slice.call(document.querySelectorAll(o.arg)); }
                    else {
                        for (j = 0; j < set.length; j++) {
                            var found = set[j].querySelectorAll(o.arg);
                            for (k = 0; k < found.length; k++) { next.push(found[k]); }
                        }
                    }
                    break;
                case 'has-text':
                    var test = textMatcher(o.arg);
                    if (!test || set === null) { return null; }
                    next = set.filter(function (e) { return test(e.textContent || ''); });
                    break;
                case 'min-text-length':
                    var n = parseInt(o.arg, 10);
                    if (set === null || !(n >= 0)) { return null; }
                    next = set.filter(function (e) { return (e.textContent || '').length >= n; });
                    break;
                case 'matches-path':
                    var pt = textMatcher(o.arg);
                    if (!pt) { return null; }
                    if (!pt(location.pathname + location.search)) { return []; }
                    next = set === null ? [] : set;
                    break;
                case 'upward':
                    if (set === null) { return null; }
                    var up = /^\d+$/.test(o.arg) ? parseInt(o.arg, 10) : -1;
                    for (j = 0; j < set.length; j++) {
                        el = set[j];
                        if (up >= 1 && up < 256) { for (k = 0; k < up && el; k++) { el = el.parentElement; } }
                        else if (up === -1) { el = el.parentElement && el.parentElement.closest(o.arg); }
                        else { el = null; }
                        if (el) { next.push(el); }
                    }
                    break;
                default:
                    return null; // unsupported operator: ignore the whole rule
            }
            set = next;
        }
        return set;
    }
    function apply(rule) {
        var els;
        try { els = select(rule.selector); } catch (e) { return false; }
        if (els === null) { return false; }
        var a = rule.action;
        for (var i = 0; i < els.length; i++) {
            var el = els[i];
            if (!a) { el.style.setProperty('display', 'none', 'important'); continue; }
            switch (a.type) {
                case 'remove': el.remove(); break;
                case 'style': el.setAttribute('style', (el.getAttribute('style') || '') + ';' + a.arg); break;
                case 'remove-attr': el.removeAttribute(a.arg); break;
                case 'remove-class': el.classList.remove(a.arg); break;
            }
        }
        return true;
    }
    // Drop rules the first run proved unsupported so they aren't retried.
    function runProcedural() {
        rules = rules.filter(apply);
    }
    var procTimer = 0;
    function scheduleProcedural() {
        if (!rules.length || procTimer) { return; }
        procTimer = setTimeout(function () { procTimer = 0; rules.forEach(function (r) { try { apply(r); } catch (e) { } }); }, 250);
    }

    // ---- generic class/id rules (host round trip)
    var cw = window.chrome && window.chrome.webview;
    var seenC = new Set(), seenI = new Set(), qc = [], qi = [], sendTimer = 0;
    function note(el) {
        if (el.nodeType !== 1) { return; }
        if (el.id && !seenI.has(el.id)) { seenI.add(el.id); qi.push(el.id); }
        var cl = el.classList;
        for (var i = 0; cl && i < cl.length; i++) {
            if (!seenC.has(cl[i])) { seenC.add(cl[i]); qc.push(cl[i]); }
        }
    }
    function scan(root) {
        note(root);
        if (!root.querySelectorAll) { return; }
        var all = root.querySelectorAll('[class],[id]');
        for (var i = 0; i < all.length; i++) { note(all[i]); }
    }
    function flush() {
        sendTimer = 0;
        while (qc.length || qi.length) {
            var msg = JSON.stringify({ c: qc.splice(0, 500), i: qi.splice(0, 500) });
            try { cw.postMessage(msg); } catch (e) { return; }
        }
    }
    function scheduleFlush() { if (!sendTimer) { sendTimer = setTimeout(flush, 120); } }

    if (!D.g && cw) {
        cw.addEventListener('message', function (ev) {
            var m = ev.data;
            if (m && m.t === 'hide' && Array.isArray(m.s)) { addCss(hideCss(m.s)); }
        });
    }
    var observing = !D.g && cw;
    function onMutations(list) {
        for (var i = 0; i < list.length; i++) {
            var m = list[i];
            if (m.type === 'attributes') { note(m.target); }
            else { for (var j = 0; j < m.addedNodes.length; j++) { scan(m.addedNodes[j]); } }
        }
        if (observing && (qc.length || qi.length)) { scheduleFlush(); }
        scheduleProcedural();
    }
    if (observing || rules.length) {
        // `attributeFilter` is only valid together with `attributes: true`.
        new MutationObserver(onMutations).observe(
            document,
            observing
                ? { childList: true, subtree: true, attributes: true, attributeFilter: ['class', 'id'] }
                : { childList: true, subtree: true },
        );
    }
    document.addEventListener('DOMContentLoaded', function () {
        if (observing) { scan(document.documentElement); scheduleFlush(); }
        runProcedural();
    });
})();
