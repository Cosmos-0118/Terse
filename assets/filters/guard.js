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
        var lastTrusted = 0;
        addEventListener('pointerdown', function (e) {
            if (!e.isTrusted) { return; }
            lastTrusted = Date.now();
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
            lastTrusted = Date.now();
            report(e.key === 'Enter' ? linkOf(document.activeElement) : '', false);
        }, true);
        // Clicks inside an iframe never reach this document. A viewport-sized iframe in a
        // positioned layer (an ad overlay) that takes focus is reported so the host can refuse
        // the window it opens.
        var overlayFrame = null, overlayOpen = false;
        var isOverlayFrame = function (f) {
            try {
                if (!f || f.tagName !== 'IFRAME') { return false; }
                var r = f.getBoundingClientRect();
                if (r.width < innerWidth * 0.6 || r.height < innerHeight * 0.6) { return false; }
                for (var n = f; n && n !== document.body && n !== document.documentElement; n = n.parentElement) {
                    var p = getComputedStyle(n).position;
                    if (p === 'fixed' || p === 'absolute' || p === 'sticky') { return true; }
                }
            } catch (err) { /* ignore */ }
            return false;
        };
        var checkOverlay = function () {
            var f = document.activeElement;
            var now = isOverlayFrame(f);
            overlayFrame = now ? f : overlayFrame;
            if (now !== overlayOpen) {
                overlayOpen = now;
                try { wv.postMessage(JSON.stringify({ t: 'ov', v: now })); } catch (err) { /* ignore */ }
            }
        };
        var later = function () { setTimeout(checkOverlay, 0); };
        addEventListener('blur', later, true);
        addEventListener('focus', later, true);

        // Unprompted overlays are removed before they can swallow the first click. An ad layer
        // appears on its own after the page has loaded; a real dialog (login, consent, video
        // lightbox) appears after the user did something, or comes from a well-known provider.
        var TRUSTED = /(^|\.)(google\.com|gstatic\.com|recaptcha\.net|hcaptcha\.com|cloudflare\.com|stripe\.com|paypal\.com|youtube\.com|youtube-nocookie\.com|vimeo\.com|disqus\.com|sourcepoint\.com|onetrust\.com|cookiebot\.com|didomi\.io|quantcast\.com|usercentrics\.eu|trustarc\.com|typeform\.com|calendly\.com|intercom\.io|zendesk\.com|facebook\.com|twitter\.com|x\.com|apple\.com|microsoft\.com|live\.com|auth0\.com|okta\.com)$/i;
        var baseOf = function (h) { return String(h).split('.').slice(-2).join('.'); };
        var framedByUser = function (f) {
            try {
                var h = new URL(f.src, location.href).hostname;
                return !!f.getAttribute('src') && /^https?:/i.test(f.src) &&
                    (baseOf(h) === baseOf(location.hostname) || TRUSTED.test(h));
            } catch (err) { return false; }
        };
        var zapNode = function (el) {
            try {
                el.style.setProperty('display', 'none', 'important');
                el.style.setProperty('pointer-events', 'none', 'important');
                if (el.tagName === 'IFRAME') { el.setAttribute('src', 'about:blank'); }
                wv.postMessage(JSON.stringify({ t: 'ad' }));
            } catch (err) { /* ignore */ }
        };
        var watch = function (el) {
            if (el.__terse || el.nodeType !== 1) { return; }
            el.__terse = 1;
            var quiet = Date.now() - lastTrusted > 2500;
            [30, 400, 1500].forEach(function (ms) {
                setTimeout(function () {
                    if (!quiet || !el.isConnected || el.__zapped) { return; }
                    var bad = el.tagName === 'IFRAME' ? (isOverlayFrame(el) && !framedByUser(el)) : isGlass(el);
                    if (bad) { el.__zapped = 1; zapNode(el); }
                }, ms);
            });
        };
        var scan = function (n) {
            if (n.nodeType !== 1) { return; }
            if (n.tagName === 'IFRAME') { watch(n); return; }
            watch(n);
            var kids = n.children || [];
            for (var i = 0; i < kids.length && i < 20; i++) { watch(kids[i]); }
            var fr = n.querySelectorAll ? n.querySelectorAll('iframe') : [];
            for (var j = 0; j < fr.length && j < 10; j++) { watch(fr[j]); }
        };
        try {
            new MutationObserver(function (list) {
                // Elements the parser inserted while loading are the page itself.
                if (document.readyState === 'loading') { return; }
                for (var i = 0; i < list.length; i++) {
                    var add = list[i].addedNodes;
                    for (var j = 0; j < add.length; j++) { scan(add[j]); }
                }
            }).observe(document, { childList: true, subtree: true });
        } catch (err) { /* ignore */ }
        // The host caught a popup/redirect right after a glass-pane click: kill that layer.
        wv.addEventListener('message', function (ev) {
            var m = ev.data;
            if (m && m.t === 'zap' && m.f) {
                try {
                    if (overlayFrame) { overlayFrame.style.setProperty('display', 'none', 'important'); }
                } catch (err) { /* ignore */ }
                overlayFrame = null;
                overlayOpen = false;
                return;
            }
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
