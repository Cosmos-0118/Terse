// Terse page guard: registered once per tab (and removed when shields are off).
//  - reports trusted pointer/key gestures (and the clicked link) so the host can tell a real
//    click from a script-opened pop-under;
//  - stops history.pushState flooding (back-button traps) when the page has no user activation;
//  - rate-limits alert/confirm/prompt loops that lock a tab.
(function () {
    'use strict';
    // Never run in internal browser/extension frames or Chromium's synthetic PDF viewer document.
    if (!/^https?:$/i.test(location.protocol) || document.contentType === 'application/pdf') {
        return;
    }
    var wv = window.chrome && window.chrome.webview;
    function active() {
    }

    // Temporary telemetry: the host swaps this for true when it writes telemetry.log.
    var TEL = __TELEMETRY__;
    var tlog = function (m) {
        if (!TEL || !wv) { return; }
        try {
            var where = window.top === window ? 'top' : 'frame ' + String(location.href).slice(0, 140);
            wv.postMessage(JSON.stringify({ t: 'log', m: where + ' | ' + m }));
        } catch (e) { /* ignore */ }
    };
    var desc = function (el) {
        try {
            if (!el || !el.tagName) { return String(el); }
            var r = el.getBoundingClientRect(), cs = getComputedStyle(el);
            var cls = typeof el.className === 'string' && el.className.trim()
                ? '.' + el.className.trim().split(/\s+/).slice(0, 4).join('.') : '';
            return el.tagName.toLowerCase() + (el.id ? '#' + el.id : '') + cls +
                ' rect=' + Math.round(r.left) + ',' + Math.round(r.top) + ' ' + Math.round(r.width) + 'x' + Math.round(r.height) +
                ' pos=' + cs.position + ' z=' + cs.zIndex + ' opacity=' + cs.opacity + ' bg=' + cs.backgroundColor +
                ' pe=' + cs.pointerEvents + ' children=' + el.childElementCount +
                (el.tagName === 'IFRAME' ? ' src=' + String(el.getAttribute('src') || '(none)').slice(0, 140) + (el.hasAttribute('srcdoc') ? ' srcdoc' : '') : '') +
                (el.tagName === 'A' ? ' href=' + String(el.href).slice(0, 140) : '');
        } catch (e) { return 'desc-error'; }
    };
    // The message that tells the host an ad layer was removed. While diagnostics are on it also
    // says which layer and why, so the log explains the removal without any extra switch.
    var adMsg = function (el, why) {
        var m = { t: 'ad' };
        if (TEL) { m.d = (why + ' page=' + String(location.href).slice(0, 140) + ' el=' + desc(el)).slice(0, 700); }
        return JSON.stringify(m);
    };
    if (TEL && wv) {
        // Every frame: what was clicked, and every window.open with who/when/why.
        tlog('guard installed readyState=' + document.readyState);
        ['pointerdown', 'click'].forEach(function (type) {
            addEventListener(type, function (e) {
                tlog(type + ' trusted=' + e.isTrusted + ' at=' + e.clientX + ',' + e.clientY +
                    ' activation=' + active() + ' target=' + desc(e.target));
            }, true);
        });
        try {
            var origOpen = window.open;
            window.open = function () {
                var a = [].slice.call(arguments).slice(0, 3).map(function (x) { return String(x).slice(0, 160); });
                tlog('window.open(' + JSON.stringify(a) + ') activation=' + active() + ' stack=' +
                    String(new Error().stack || '').split('\n').slice(2, 5).join(' <- ').slice(0, 400));
                return origOpen.apply(this, arguments);
            };
        } catch (e) { /* ignore */ }
        addEventListener('message', function (e) {
            var d = '';
            try { d = typeof e.data === 'string' ? e.data : JSON.stringify(e.data); } catch (err) { d = '(unserialisable)'; }
            tlog('postMessage received origin=' + e.origin + ' data=' + String(d).slice(0, 300));
        }, true);

        var stackOf = function () {
            return String(new Error().stack || '').split('\n').slice(3, 6).map(function (s) { return s.trim(); }).join(' <- ').slice(0, 420);
        };
        var budget = { listen: 250, dom: 400, misc: 200 };
        var spend = function (k) { return budget[k]-- > 0; };
        // Who listens for clicks globally (the usual pop-under hook), and who clicks programmatically.
        try {
            var origAdd = EventTarget.prototype.addEventListener;
            var WATCHED = { click: 1, mousedown: 1, mouseup: 1, pointerdown: 1, pointerup: 1, touchstart: 1, auxclick: 1, contextmenu: 1, beforeunload: 1, unload: 1 };
            EventTarget.prototype.addEventListener = function (type) {
                try {
                    if (WATCHED[type] && spend('listen')) {
                        var t = this;
                        var big = t === window || t === document || t === document.documentElement || t === document.body;
                        if (!big && t && t.getBoundingClientRect) {
                            var r = t.getBoundingClientRect();
                            big = r.width >= innerWidth * 0.5 && r.height >= innerHeight * 0.5;
                        }
                        if (big) {
                            tlog('LISTENER ' + type + ' on ' + (t === window ? 'window' : t === document ? 'document' : desc(t)) +
                                (arguments[2] === true || (arguments[2] && arguments[2].capture) ? ' capture' : '') +
                                (arguments[2] && arguments[2].once ? ' once' : '') + ' from ' + stackOf());
                        }
                    }
                } catch (err) { /* ignore */ }
                return origAdd.apply(this, arguments);
            };
            var origClick = HTMLElement.prototype.click;
            HTMLElement.prototype.click = function () {
                if (spend('misc')) { tlog('SCRIPT-CLICK on ' + desc(this) + ' activation=' + active() + ' from ' + stackOf()); }
                return origClick.apply(this, arguments);
            };
            var origDispatch = EventTarget.prototype.dispatchEvent;
            EventTarget.prototype.dispatchEvent = function (ev) {
                try {
                    if (ev && ev.isTrusted === false && /^(click|mousedown|mouseup|pointerdown|pointerup|auxclick)$/.test(ev.type) && spend('misc')) {
                        tlog('SYNTHETIC-EVENT ' + ev.type + ' to ' + desc(this) + ' from ' + stackOf());
                    }
                } catch (err) { /* ignore */ }
                return origDispatch.apply(this, arguments);
            };
            var origSubmit = HTMLFormElement.prototype.submit;
            HTMLFormElement.prototype.submit = function () {
                if (spend('misc')) { tlog('FORM-SUBMIT action=' + this.action + ' target=' + this.target + ' from ' + stackOf()); }
                return origSubmit.apply(this, arguments);
            };
            var origWrite = Document.prototype.write;
            Document.prototype.write = function () {
                if (spend('misc')) { tlog('document.write len=' + String(arguments[0]).length + ' head=' + String(arguments[0]).slice(0, 160).replace(/\s+/g, ' ') + ' from ' + stackOf()); }
                return origWrite.apply(this, arguments);
            };
            var origPush = History.prototype.pushState;
            History.prototype.pushState = function () {
                if (spend('misc')) { tlog('history.pushState ' + String(arguments[2]).slice(0, 160) + ' activation=' + active() + ' from ' + stackOf()); }
                return origPush.apply(this, arguments);
            };
        } catch (e) { /* ignore */ }
        addEventListener('beforeunload', function () { tlog('beforeunload'); }, true);
        addEventListener('pagehide', function () { tlog('pagehide'); }, true);
        document.addEventListener('visibilitychange', function () { tlog('visibility=' + document.visibilityState); }, true);
        addEventListener('DOMContentLoaded', function () { tlog('DOMContentLoaded'); }, true);
        addEventListener('load', function () { tlog('load'); }, true);
        // Everything the page adds after it has parsed: iframes, scripts, links, big layers.
        try {
            new MutationObserver(function (list) {
                var parsed = document.readyState !== 'loading';
                list.forEach(function (rec) {
                    [].forEach.call(rec.addedNodes, function (n) {
                        if (n.nodeType !== 1 || !spend('dom')) { return; }
                        var tag = n.tagName;
                        if (tag === 'SCRIPT') {
                            tlog('DOM+ script src=' + String(n.src || '(inline len ' + (n.textContent || '').length + ')').slice(0, 200) + ' parsed=' + parsed);
                        } else if (tag === 'IFRAME' || (parsed && (tag === 'A' && n.target === '_blank'))) {
                            tlog('DOM+ ' + desc(n) + ' parsed=' + parsed + ' by=' + String(n.parentElement && n.parentElement.tagName));
                        }
                        setTimeout(function () {
                            try {
                                if (!n.isConnected || tag === 'SCRIPT') { return; }
                                var r = n.getBoundingClientRect();
                                var fpos = getComputedStyle(n).position;
                                if ((fpos === 'fixed' || fpos === 'sticky') && r.width >= 100 && r.height >= 60 && parsed && tag !== 'IFRAME') {
                                    tlog('DOM+ FIXED ' + desc(n) + ' text=' + String(n.textContent || '').trim().slice(0, 80));
                                }
                                if (r.width >= innerWidth * 0.4 && r.height >= innerHeight * 0.4 && tag !== 'IFRAME') {
                                    tlog('DOM+ BIG ' + desc(n) + ' parsed=' + parsed + ' text=' + String(n.textContent || '').trim().slice(0, 60));
                                }
                            } catch (err) { /* ignore */ }
                        }, 60);
                    });
                });
            }).observe(document, { childList: true, subtree: true });
        } catch (e) { /* ignore */ }
    }

    if (window.top === window && wv) {
        var report = function (href, glass, interactive) {
            try {
                wv.postMessage(JSON.stringify({ t: 'click', h: href, o: !!glass, i: interactive !== false }));
            } catch (e) { /* ignore */ }
        };
        // Something a person clicks on purpose: a control, a link, or anything styled as one.
        var CONTROLS = 'a[href],button,input,select,textarea,label,summary,option,video,audio,[role=button],[role=link],[role=menuitem],[role=tab],[role=checkbox],[role=switch],[role=option],[role=combobox],[contenteditable=""],[contenteditable=true],[onclick],[tabindex]:not([tabindex="-1"])';
        var interactive = function (el) {
            try {
                if (el.closest && el.closest(CONTROLS)) { return true; }
                for (var n = el, i = 0; n && n.nodeType === 1 && i < 6; n = n.parentElement, i++) {
                    if (getComputedStyle(n).cursor === 'pointer') { return true; }
                }
            } catch (err) { return true; }
            return false;
        };
        var linkOf = function (el) {
            var a = null;
            try { a = el && el.closest ? el.closest('a[href]') : null; } catch (err) { a = null; }
            return a && /^https?:/i.test(a.href) ? a.href : '';
        };
        // A click-jacking "glass pane": an empty, invisible layer covering most of the viewport
        // (possibly built of several nested empty divs). Ad scripts add one at the top z-index
        // and open their window when it is clicked; the page behind it looks dead.
        var clearBg = function (cs) {
            var bg = /^rgba\(\s*\d+,\s*\d+,\s*\d+,\s*([\d.]+)\s*\)$/.exec(cs.backgroundColor);
            return (cs.backgroundColor === 'transparent' || (bg && parseFloat(bg[1]) < 0.05)) && cs.backgroundImage === 'none';
        };
        var SKIP = { STYLE: 1, SCRIPT: 1, NOSCRIPT: 1, TEMPLATE: 1, LINK: 1, META: 1, BR: 1, WBR: 1 };
        var VISUAL = { IMG: 1, SVG: 1, CANVAS: 1, VIDEO: 1, AUDIO: 1, PICTURE: 1, OBJECT: 1, EMBED: 1, INPUT: 1, BUTTON: 1, SELECT: 1, TEXTAREA: 1 };
        var ownText = function (n) {
            for (var c = n.firstChild; c; c = c.nextSibling) {
                if (c.nodeType === 3 && c.nodeValue.trim()) { return c.nodeValue.trim().slice(0, 30); }
            }
            return '';
        };
        // What visible thing (text, picture, control, coloured box) lives inside `root`, if any.
        // Hidden, collapsed and transparent descendants (and <style>/<script>) don't count.
        var contentIn = function (root) {
            var t = ownText(root);
            if (t) { return 'text:' + t; }
            var all = root.querySelectorAll('*');
            if (all.length > 80) { return 'many-children:' + all.length; }
            for (var i = 0; i < all.length; i++) {
                var n = all[i], tag = String(n.tagName).toUpperCase();
                if (SKIP[tag]) { continue; }
                var cs = getComputedStyle(n);
                if (cs.display === 'none' || cs.visibility === 'hidden' || parseFloat(cs.opacity) < 0.05) { continue; }
                var r = n.getBoundingClientRect();
                if (r.width < 3 || r.height < 3) { continue; }
                if (VISUAL[tag]) { return 'visual:' + tag; }
                if (!clearBg(cs)) { return 'bg:' + tag + ' ' + cs.backgroundColor + ' ' + cs.backgroundImage.slice(0, 40); }
                t = ownText(n);
                if (t) { return 'text:' + t; }
            }
            return '';
        };
        // A text field the person can type into: <input>/<textarea>, a contenteditable region
        // (CodeMirror, ProseMirror, Monaco, Quill, ...) or an ARIA textbox.
        var isEditable = function (n) {
            var tag = String(n.tagName).toUpperCase();
            if (tag === 'TEXTAREA') { return true; }
            if (tag === 'INPUT') { return !/^(hidden|button|submit|reset|image|checkbox|radio|file|range|color)$/i.test(n.getAttribute('type') || ''); }
            var ce = n.getAttribute('contenteditable');
            if (ce !== null && ce.toLowerCase() !== 'false') { return true; }
            return /^(textbox|searchbox|combobox)$/i.test(n.getAttribute('role') || '');
        };
        // The first visible editable control at or inside `root`, as a description, else ''.
        // Ad panes are empty layers with nothing to type into; a full-size transparent host that
        // wraps an editor (a code/rich-text editor mounted in `position:absolute; inset:0`) is the
        // page's own UI, and zapping it steals the focus from the field the person clicked.
        var editableIn = function (root) {
            var all = [root].concat([].slice.call(root.querySelectorAll('*'), 0, 400));
            for (var i = 0; i < all.length; i++) {
                var n = all[i];
                if (!isEditable(n)) { continue; }
                var cs = getComputedStyle(n), r = n.getBoundingClientRect();
                if (cs.display === 'none' || cs.visibility === 'hidden' || r.width < 3 || r.height < 3) { continue; }
                return String(n.tagName).toLowerCase();
            }
            return '';
        };
        // '' when `el` is a glass pane, otherwise why it isn't.
        var whyNotGlass = function (el) {
            try {
                if (!el || el.nodeType !== 1 || el === document.body || el === document.documentElement) { return 'root'; }
                if (VISUAL[String(el.tagName).toUpperCase()]) { return 'visual:' + el.tagName; }
                var cs = getComputedStyle(el);
                if (cs.position !== 'fixed' && cs.position !== 'absolute') { return 'position=' + cs.position; }
                if (cs.pointerEvents === 'none') { return 'pointer-events:none'; }
                var r = el.getBoundingClientRect();
                if (r.width < innerWidth * 0.5 || r.height < innerHeight * 0.5) { return 'small ' + Math.round(r.width) + 'x' + Math.round(r.height); }
                var editable = editableIn(el);
                if (editable) { return 'editable:' + editable; }
                if (parseFloat(cs.opacity) < 0.05) { return ''; }
                if (!clearBg(cs)) { return 'own-bg ' + cs.backgroundColor + ' ' + cs.backgroundImage.slice(0, 40); }
                return contentIn(el);
            } catch (err) { return 'error'; }
        };
        var isGlass = function (el) { return whyNotGlass(el) === ''; };
        // The glass layer a click landed on: the target itself or one of its ancestors.
        var glassRoot = function (el) {
            for (var n = el, i = 0; n && n.nodeType === 1 && n !== document.body && n !== document.documentElement && i < 8; n = n.parentElement, i++) {
                if (isGlass(n)) { return n; }
            }
            return null;
        };
        var hideNode = function (el) {
            try {
                el.style.setProperty('display', 'none', 'important');
                el.style.setProperty('pointer-events', 'none', 'important');
            } catch (err) { /* ignore */ }
        };
        var lastGlass = null;
        var lastTrusted = 0;
        // A click that lands on a glass pane is taken away from the page's scripts (the ad's
        // handlers never see it), the pane is removed, and the click is replayed on whatever
        // was underneath, so the first click on the real page still works.
        var gesture = null;
        var swallowed = ['pointerup', 'mousedown', 'mouseup', 'click', 'auxclick', 'dblclick', 'touchstart', 'touchend', 'contextmenu'];
        swallowed.forEach(function (type) {
            addEventListener(type, function (e) {
                if (!gesture || !e.isTrusted || Date.now() > gesture.until) { return; }
                e.stopImmediatePropagation();
                e.preventDefault();
                if (type === 'pointerup' && !gesture.done) {
                    gesture.done = true;
                    try {
                        var t = document.elementFromPoint(gesture.x, gesture.y);
                        tlog('REPLAY click on ' + desc(t));
                        if (t) {
                            if (t.focus) { try { t.focus({ preventScroll: true }); } catch (err) { /* ignore */ } }
                            if (typeof t.click === 'function') { t.click(); } else {
                                t.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, view: window, clientX: gesture.x, clientY: gesture.y }));
                            }
                        }
                    } catch (err) { /* ignore */ }
                }
                if (type === 'click') { gesture = null; }
            }, true);
        });
        addEventListener('pointerdown', function (e) {
            if (!e.isTrusted) { return; }
            lastTrusted = Date.now();
            var el = e.target, href = '', glass = false, root = glassRoot(el);
            if (TEL) {
                try {
                    var stack = document.elementsFromPoint(e.clientX, e.clientY).slice(0, 6).map(desc).join(' || ');
                    var cands = [];
                    for (var cn = el, ci = 0; cn && cn.nodeType === 1 && ci < 10; cn = cn.parentElement, ci++) {
                        var cp = getComputedStyle(cn).position;
                        if (cp === 'fixed' || cp === 'absolute') { cands.push(desc(cn) + ' WHY-NOT=' + (whyNotGlass(cn) || 'none(glass)')); }
                    }
                    tlog('CLICK-STACK glassRoot=' + (root ? 'YES ' + desc(root) : 'no') + ' overlayOpen=' + overlayOpen +
                        ' interactive=' + interactive(el) + ' positioned-ancestors: ' + cands.join(' ;; ') + ' stack: ' + stack);
                } catch (err) { /* ignore */ }
            }
            if (root) {
                glass = true;
                lastGlass = root;
                // A real link under the pane is what the user was aiming at.
                try {
                    var under = document.elementsFromPoint(e.clientX, e.clientY);
                    for (var i = 0; i < under.length && !href; i++) {
                        if (under[i] !== root && !root.contains(under[i])) { href = linkOf(under[i]); }
                    }
                } catch (err) { /* ignore */ }
                hideNode(root);
                root.__zapped = 1;
                try { wv.postMessage(adMsg(root, 'glass-click')); } catch (err) { /* ignore */ }
                gesture = { until: Date.now() + 1500, x: e.clientX, y: e.clientY, done: false };
                e.stopImmediatePropagation();
                e.preventDefault();
            } else {
                href = linkOf(el);
                lastGlass = null;
            }
            report(href, glass, interactive(el));
        }, true);
        addEventListener('keydown', function (e) {
            if (!e.isTrusted) { return; }
            lastTrusted = Date.now();
            report(e.key === 'Enter' ? linkOf(document.activeElement) : '', false, true);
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
            // Popups from any big frame are refused, but only a floating one is removed later.
            overlayFrame = now ? (floating(f) ? f : null) : overlayFrame;
            tlog('focus check active=' + desc(f) + ' => overlay=' + now);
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
        var zapNode = function (el, why) {
            try {
                var msg = adMsg(el, why); // described before it is hidden, so the rect and src are real
                el.style.setProperty('display', 'none', 'important');
                el.style.setProperty('pointer-events', 'none', 'important');
                if (el.tagName === 'IFRAME') { el.setAttribute('src', 'about:blank'); }
                wv.postMessage(msg);
            } catch (err) { /* ignore */ }
        };
        // Pop-up cards (corner toasts, "your device is infected" boxes, sponsor widgets) are
        // frames the ad script builds itself, with no address of their own, in a fixed layer.
        // Google's own pages build their account / app-launcher card the same way (a floating
        // frame with no address attribute, navigated by script), so they are never judged by it.
        var OWN_PAGE = /(^|\.)google\.[a-z]{2,3}(\.[a-z]{2})?$/i.test(location.hostname);
        var blankFrame = function (f) {
            if (OWN_PAGE) { return false; }
            var s = f.getAttribute('src');
            return f.hasAttribute('srcdoc') || !s || /^\s*(about:blank|javascript:)/i.test(s);
        };
        var floating = function (f) {
            for (var n = f; n && n.nodeType === 1 && n !== document.documentElement; n = n.parentElement) {
                var cs = getComputedStyle(n);
                if (cs.position === 'fixed') { return true; }
                if (cs.position === 'absolute' && parseInt(cs.zIndex, 10) >= 1000) { return true; }
            }
            return false;
        };
        var suspiciousFrame = function (f) {
            try {
                if (!blankFrame(f)) { return false; }
                var r = f.getBoundingClientRect();
                return r.width >= 80 && r.height >= 60 && floating(f);
            } catch (err) { return false; }
        };
        var watch = function (el) {
            if (el.__terse || el.nodeType !== 1) { return; }
            el.__terse = 1;
            var quiet = Date.now() - lastTrusted > 2500;
            // Held out of sight from the moment it appears until it proves harmless.
            if (quiet && el.tagName === 'IFRAME' && blankFrame(el)) {
                el.__held = 1;
                try { el.style.setProperty('visibility', 'hidden', 'important'); } catch (err) { /* ignore */ }
            }
            [0, 30, 400, 1500, 4000].forEach(function (ms) {
                var run = function () {
                    if (!el.isConnected || el.__zapped) { return; }
                    var frame = el.tagName === 'IFRAME';
                    // A big frame is only an ad layer when it floats above the page; an embedded
                    // player inside an absolutely positioned wrapper is part of the page.
                    var bad = frame ? ((isOverlayFrame(el) && floating(el) && !framedByUser(el)) || suspiciousFrame(el)) : isGlass(el);
                    if (!bad && el.__held) {
                        var hr = el.getBoundingClientRect();
                        if ((hr.width > 0 && hr.height > 0) || ms >= 1500) {
                            el.__held = 0;
                            try { el.style.removeProperty('visibility'); } catch (err) { /* ignore */ }
                        }
                    }
                    var why = frame || !TEL ? '' : whyNotGlass(el);
                    if (TEL && (frame || bad || (why && !/^(position=|small|hidden|root|pointer)/.test(why)))) {
                        tlog('WATCH +' + ms + 'ms quiet=' + quiet + ' bad=' + bad + (why ? ' why-not=' + why : '') + (frame ? ' overlayFrame=' + isOverlayFrame(el) + ' trustedOrSameSite=' + framedByUser(el) : '') + ' el=' + desc(el));
                    }
                    // Ad panes sit at the very top of the stacking order, whenever they appear.
                    var top = false;
                    try { top = !frame && parseInt(getComputedStyle(el).zIndex, 10) >= 2147483000; } catch (err) { /* ignore */ }
                    if (!quiet && !top) { return; }
                    if (bad) {
                        el.__zapped = 1; el.__held = 0;
                        zapNode(el, (frame ? (suspiciousFrame(el) ? 'blank-floating-frame' : 'overlay-frame') : 'glass-pane') + ' after=' + ms + 'ms');
                    }
                };
                if (ms === 0) { run(); } else { setTimeout(run, ms); }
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
                if (document.readyState === 'loading') {
                    if (TEL) {
                        for (var k = 0; k < list.length; k++) {
                            for (var q = 0; q < list[k].addedNodes.length; q++) {
                                var nd = list[k].addedNodes[q];
                                if (nd.tagName === 'IFRAME') { tlog('SKIPPED iframe added while parsing: ' + desc(nd)); }
                            }
                        }
                    }
                    return;
                }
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
