// Terse playback tracker: reports how far the page's main video has played, so a restored or
// reloaded-after-discard tab can resume there (YouTube's own resume point is often stale when the
// browser closes before the page's last progress ping).
(function () {
    'use strict';
    if (window.top !== window || window.__terseMedia || !/^https?:$/i.test(location.protocol)) {
        return;
    }
    window.__terseMedia = true;
    var wv = window.chrome && window.chrome.webview;
    if (!wv) { return; }
    var last = 0, sent = -1, sentHref = '';
    var post = function (v, force) {
        // Long, audible videos only: skips muted autoplay previews and short clips.
        if (!v || v.tagName !== 'VIDEO' || v.muted || !isFinite(v.duration) || v.duration < 60) {
            return;
        }
        var now = Date.now();
        if (!force && now - last < 5000) { return; }
        last = now;
        var t = v.currentTime;
        // Finished (or barely started): nothing to resume.
        if (v.ended || t < 5 || v.duration - t < 10) { t = 0; }
        t = Math.floor(t);
        var href = location.href;
        if (t === sent && href === sentHref) { return; }
        sent = t;
        sentHref = href;
        try { wv.postMessage(JSON.stringify({ t: 'media', h: href, s: t })); } catch (e) { /* ignore */ }
    };
    document.addEventListener('timeupdate', function (e) { post(e.target, false); }, true);
    ['pause', 'seeked', 'ended'].forEach(function (n) {
        document.addEventListener(n, function (e) { post(e.target, true); }, true);
    });
    var flush = function () {
        var vs = document.getElementsByTagName('video');
        for (var i = 0; i < vs.length; i++) { post(vs[i], true); }
    };
    addEventListener('pagehide', flush, true);
    document.addEventListener('visibilitychange', function () {
        if (document.visibilityState === 'hidden') { flush(); }
    }, true);
})();
