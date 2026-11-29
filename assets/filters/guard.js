// Terse page guard: registered once per tab (and removed when shields are off).
//  - reports trusted pointer/key gestures (and the clicked link) so the host can tell a real
//    click from a script-opened pop-under;
//  - stops history.pushState flooding (back-button traps) when the page has no user activation;
//  - rate-limits alert/confirm/prompt loops that lock a tab.
(function () {
    'use strict';
    var wv = window.chrome && window.chrome.webview;
    function active() {
        return !!(navigator.userActivation && navigator.userActivation.isActive);
    }

    if (window.top === window && wv) {
        var report = function (href, glass) {
            try { wv.postMessage(JSON.stringify({ t: 'click', h: href, o: !!glass })); } catch (e) { /* ignore */ }
        };
        var linkOf = function (el) {
            var a = null;
            try { a = el && el.closest ? el.closest('a[href]') : null; } catch (err) { a = null; }
            return a && /^https?:/i.test(a.href) ? a.href : '';
        };
        // A click-jacking "glass pane": an empty, invisible layer covering most of the viewport.
        // Only reported; the host acts on it when the click also opens/redirects to another site.
        var isGlass = function (el) {
            try {
                if (!el || el === document.body || el === document.documentElement) { return false; }
                var cs = getComputedStyle(el);
                if (cs.position !== 'fixed' && cs.position !== 'absolute') { return false; }
                var r = el.getBoundingClientRect();
                if (r.width < innerWidth * 0.5 || r.height < innerHeight * 0.5) { return false; }
                if ((el.textContent || '').trim() ||
                    el.querySelector('a[href],button,input,select,textarea,video,audio,img,svg,canvas,iframe')) { return false; }
                var bg = /^rgba\(\s*\d+,\s*\d+,\s*\d+,\s*([\d.]+)\s*\)$/.exec(cs.backgroundColor);
                var clear = cs.backgroundColor === 'transparent' || (bg && parseFloat(bg[1]) < 0.05);
                return parseFloat(cs.opacity) < 0.05 || (clear && cs.backgroundImage === 'none');
            } catch (err) { return false; }
        };
        var lastGlass = null;
        addEventListener('pointerdown', function (e) {
            if (!e.isTrusted) { return; }
            var el = e.target, href = '', glass = false;
            // Checked before the link test: an invisible full-screen <a href=ad> is a pane too.
            if (isGlass(el)) {
                glass = true;
                lastGlass = el;
                // A real link under the pane is what the user was aiming at.
                try {
                    var under = document.elementsFromPoint(e.clientX, e.clientY);
                    for (var i = 0; i < under.length && !href; i++) {
                        if (under[i] !== el) { href = linkOf(under[i]); }
                    }
                } catch (err) { /* ignore */ }
            } else {
                href = linkOf(el);
                lastGlass = null;
            }
            report(href, glass);
        }, true);
        addEventListener('keydown', function (e) {
            if (!e.isTrusted) { return; }
            report(e.key === 'Enter' ? linkOf(document.activeElement) : '', false);
        }, true);
        // The host caught a popup/redirect right after a glass-pane click: kill that layer.
        wv.addEventListener('message', function (ev) {
            var m = ev.data;
            if (m && m.t === 'zap' && lastGlass) {
                try {
                    lastGlass.style.setProperty('display', 'none', 'important');
                    lastGlass.style.setProperty('pointer-events', 'none', 'important');
                } catch (err) { /* ignore */ }
                lastGlass = null;
            }
        });
    }

    // Normal single-page apps push a handful of states on load; a trap pushes continuously.
    try {
        var pushes = [];
        var push = history.pushState;
        history.pushState = function () {
            if (!active()) {
                var now = Date.now();
                pushes = pushes.filter(function (t) { return now - t < 3000; });
                if (pushes.length >= 5) { return; }
                pushes.push(now);
            }
            return push.apply(this, arguments);
        };
    } catch (e) { /* history unavailable */ }

    ['alert', 'confirm', 'prompt'].forEach(function (name) {
        var orig = window[name];
        if (typeof orig !== 'function') { return; }
        var count = 0, since = 0;
        window[name] = function () {
            var now = Date.now();
            if (now - since > 10000) { since = now; count = 0; }
            if (!active() && ++count > 2) {
                return name === 'confirm' ? false : name === 'prompt' ? null : undefined;
            }
            return orig.apply(this, arguments);
        };
    });
})();
