//! Terse's own "can't reach this page" document, written over the browser's built-in error page
//! when a navigation fails at the network level.

use std::sync::Mutex;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_WEB_ERROR_STATUS, COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT,
    COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED, COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET,
    COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED, COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
    COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE, COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT,
};

use crate::ui::theme;

/// The chosen search engine's URL template (`{q}` marks the query), for the "Search for…" button.
static SEARCH: Mutex<&'static str> = Mutex::new("https://www.google.com/search?q={q}");

pub fn set_search_template(template: &'static str) {
    if let Ok(mut s) = SEARCH.lock() {
        *s = template;
    }
}

/// What went wrong, in words, plus the Chromium-style code shown under "Details".
pub(super) struct Failure {
    pub headline: &'static str,
    /// Follows the host name: "<host> …".
    pub reason: &'static str,
    pub code: &'static str,
    pub tips: &'static [&'static str],
    /// Offer a web search for the host (the name probably doesn't exist).
    pub search: bool,
}

/// The failure to show for `status`, or `None` for statuses the browser's own page should keep
/// handling (certificate interstitials, cancelled navigations, HTTP errors with a real body).
pub(super) fn failure(status: COREWEBVIEW2_WEB_ERROR_STATUS) -> Option<Failure> {
    let s = status.0;
    let f = if s == COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED.0 {
        Failure {
            headline: "We can't find that site",
            reason: "doesn't resolve to an IP address, so there's nowhere to connect.",
            code: "ERR_NAME_NOT_RESOLVED",
            tips: &[
                "Check the address for typos",
                "Make sure the site exists, or search for it instead",
                "Check your DNS settings or try another network",
            ],
            search: true,
        }
    } else if s == COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT.0 {
        Failure {
            headline: "The site refused to connect",
            reason: "is reachable but isn't accepting connections.",
            code: "ERR_CONNECTION_REFUSED",
            tips: &[
                "The site may be down for maintenance",
                "Check the address and port number",
                "Check your firewall, VPN or proxy",
            ],
            search: false,
        }
    } else if s == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET.0 {
        Failure {
            headline: "The connection was reset",
            reason: "closed the connection while the page was loading.",
            code: "ERR_CONNECTION_RESET",
            tips: &["Try again in a moment", "A firewall, VPN or proxy may be interrupting the connection"],
            search: false,
        }
    } else if s == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0 {
        Failure {
            headline: "The connection was interrupted",
            reason: "stopped responding partway through loading.",
            code: "ERR_CONNECTION_ABORTED",
            tips: &["Try again in a moment", "Check that your network connection is stable"],
            search: false,
        }
    } else if s == COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT.0 {
        Failure {
            headline: "The site took too long to respond",
            reason: "didn't answer in time. It may be busy or your connection may be slow.",
            code: "ERR_TIMED_OUT",
            tips: &["Wait a minute, then refresh", "Check your connection, VPN or proxy"],
            search: false,
        }
    } else if s == COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED.0 {
        Failure {
            headline: "You're offline",
            reason: "can't be loaded because this device has no internet connection.",
            code: "ERR_INTERNET_DISCONNECTED",
            tips: &[
                "Check network cables, modem and router",
                "Reconnect to Wi-Fi",
                "This page reloads by itself once you're back online",
            ],
            search: false,
        }
    } else if s == COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE.0 {
        Failure {
            headline: "The server can't be reached",
            reason: "can't be reached from this network.",
            code: "ERR_ADDRESS_UNREACHABLE",
            tips: &["Check your connection", "Check your VPN, proxy and firewall settings"],
            search: false,
        }
    } else {
        return None;
    };
    Some(f)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `host` of the failed address, falling back to the whole string.
fn host_label(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

const TEMPLATE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>%HOST%</title>
<meta name="color-scheme" content="%SCHEME%"><style>
*,::before{box-sizing:border-box}
html,body{margin:0;height:100%;background:%BG%;color:%FG%;font:15px/24px 'Segoe UI',system-ui,sans-serif;
  -webkit-font-smoothing:antialiased}
main{min-height:100%;display:flex;flex-direction:column;align-items:center;justify-content:center;
  text-align:center;padding:48px 24px 12vh}
canvas{display:block;width:296px;height:208px;image-rendering:pixelated;margin:0 0 24px}
h1{font-size:26px;line-height:32px;font-weight:600;letter-spacing:-.01em;margin:0 0 8px;text-wrap:balance}
p{margin:0 0 20px;max-width:440px;text-wrap:balance}
b{font-weight:600;color:%ACCENT%;word-break:break-all}
#net{display:inline-flex;align-items:center;gap:8px;height:24px;padding:0 10px;margin:0 0 20px;
  font-size:12px;line-height:1;background:%CARD%}
#net::before{content:"";width:6px;height:6px;background:currentColor}
#net.on{color:%OK%}#net.off{color:%BAD%}
ul{list-style:none;margin:0 0 28px;padding:0;text-align:left;opacity:.85}
li{position:relative;padding-left:17px}
li+li{margin-top:4px}
li::before{content:"";position:absolute;left:0;top:11px;width:5px;height:5px;background:%ACCENT%}
.row{display:flex;gap:12px;justify-content:center;flex-wrap:wrap;margin:0 0 24px}
.btn{display:inline-flex;align-items:center;justify-content:center;height:40px;min-width:120px;padding:0 24px;
  font:inherit;font-weight:600;line-height:1;white-space:nowrap;border:0;border-radius:0;cursor:pointer;
  text-decoration:none;background:%ACCENT%;color:%ON%;box-shadow:0 4px 0 %STRONG%}
.btn:hover{background:%STRONG%}
.btn:active{transform:translateY(3px);box-shadow:0 1px 0 %STRONG%}
.btn:focus-visible{outline:2px solid %FG%;outline-offset:3px}
.btn.alt{background:%CARD%;color:%FG%;box-shadow:0 4px 0 %EDGE%}
.btn.alt:hover{background:%CHIP%}
.btn.alt:active{box-shadow:0 1px 0 %EDGE%}
details{font-size:12px;line-height:18px;width:100%;max-width:520px}
summary{display:inline-flex;align-items:center;gap:6px;padding:4px 8px;cursor:pointer;user-select:none;
  list-style:none;opacity:.7}
summary::-webkit-details-marker{display:none}
summary::before{content:"";width:0;height:0;border:4px solid transparent;border-left:5px solid currentColor;
  border-right:0;transition:transform .12s}
details[open] summary::before{transform:rotate(90deg)}
summary:hover{opacity:1}
dl{display:grid;grid-template-columns:max-content 1fr;gap:6px 16px;text-align:left;margin:8px 0 0;
  padding:12px 16px;background:%CARD%}
dt{opacity:.55}dd{margin:0;opacity:.85;font-family:Consolas,monospace;word-break:break-all}
</style></head><body><main><canvas id="px"></canvas>
<h1>%HEADLINE%</h1>
<p><b>%HOST%</b> %REASON%</p>
<div id="net"></div>
<ul>%TIPS%</ul>
<div class="row"><button class="btn" onclick="location.reload()">Refresh</button>%SEARCH%</div>
<details><summary>Details</summary><dl>
<dt>Address</dt><dd>%URL%</dd><dt>Error</dt><dd>%CODE%</dd><dt>Time</dt><dd id="when"></dd>
</dl></details></main>
<script>(function(){
var W=37,H=26,c=document.getElementById('px'),g=c.getContext('2d'),t=0;
c.width=W;c.height=H;
var C=[[11.5,12,6],[18.5,9,8],[25.5,12,6],[18.5,13,7]],FG='%FG%',BG='%BG%',AC='%ACCENT%';
function px(x,y,col,a){g.globalAlpha=a;g.fillStyle=col;g.fillRect(x,y,1,1)}
function draw(){
  g.clearRect(0,0,W,H);
  var oy=Math.floor(t/5)%2,i,x,y;
  for(y=0;y<20;y++)for(x=0;x<W;x++){
    for(i=0;i<C.length;i++){
      var dx=x+.5-C[i][0],dy=y+.5-(C[i][1]+oy);
      if(dx*dx+dy*dy<=C[i][2]*C[i][2]&&y<=17+oy){px(x,y,FG,y>=15+oy?.5:(y<=4+oy?.95:.8));break}
    }
  }
  var on=Math.floor(t/4)%4;
  for(i=0;i<3;i++)px(14+i*4,12+oy,BG,on===i?1:.35);
  for(i=0;i<7;i++){
    var d=(t+i*3)%7,rx=9+i*3,ry=19+d;
    if(ry<H-1){px(rx,ry,AC,1-d/8);px(rx,ry+1,AC,.6-d/12)}
  }
  t++;
}
draw();
if(!(window.matchMedia&&matchMedia('(prefers-reduced-motion: reduce)').matches))setInterval(draw,120);
var n=document.getElementById('net');
function net(){var o=navigator.onLine;n.className=o?'on':'off';n.textContent=o?'Your device is online':'Your device is offline'}
net();addEventListener('offline',net);addEventListener('online',function(){net();location.reload()});
document.getElementById('when').textContent=new Date().toLocaleString();
})();</script></body></html>"#;

/// The error document, coloured from the active theme.
pub(super) fn page_html(url: &str, f: &Failure) -> String {
    let p = theme::palette();
    let host = host_label(url);
    let tips: String = f.tips.iter().map(|t| format!("<li>{}</li>", esc(t))).collect();
    let search = if f.search {
        let query = host.strip_prefix("www.").unwrap_or(&host);
        let template = SEARCH.lock().map_or("https://www.google.com/search?q={q}", |s| *s);
        let href = template.replace("{q}", &urlencoding::encode(query));
        format!("<a class=\"btn alt\" href=\"{}\">Search for &ldquo;{}&rdquo;</a>", esc(&href), esc(query))
    } else {
        String::new()
    };
    // Everything derived from the address goes in last so it can't inject other tokens.
    TEMPLATE
        .replace("%SCHEME%", if p.dark { "dark" } else { "light" })
        .replace("%BG%", &theme::hex(p.page))
        .replace("%FG%", &theme::hex(p.text))
        .replace("%CARD%", &theme::hex(p.card))
        .replace("%EDGE%", &theme::hex(theme::chip_hover()))
        .replace("%CHIP%", &theme::hex(theme::chip()))
        .replace("%ACCENT%", &theme::hex(p.accent))
        .replace("%STRONG%", &theme::hex(p.accent_strong))
        .replace("%OK%", &theme::hex(p.success))
        .replace("%BAD%", &theme::hex(p.danger))
        .replace("%ON%", if p.dark { "#0b0b0b" } else { "#ffffff" })
        .replace("%HEADLINE%", f.headline)
        .replace("%REASON%", f.reason)
        .replace("%TIPS%", &tips)
        .replace("%CODE%", f.code)
        .replace("%SEARCH%", &search)
        .replace("%URL%", &esc(url))
        .replace("%HOST%", &esc(&host))
}

/// Script run after a failed navigation. On Chromium's own error document (`chrome-error://`) it
/// swaps in [`page_html`] when `f` is given (the address stays the failed one, so Refresh and the
/// toolbar reload both retry it) and evaluates to `""`.
///
/// A failed navigation does not always commit an error document: a link that turns into a
/// download ends with `CONNECTION_ABORTED` while the page the user clicked from (or, for a tab's
/// first navigation, the initial blank document) is still live. That document is never touched;
/// the script evaluates to its `location.href` instead so the shell can show what is really there.
pub(super) fn settle_script(url: &str, f: Option<&Failure>) -> String {
    let html = f
        .and_then(|f| serde_json::to_string(&page_html(url, f)).ok())
        .unwrap_or_else(|| "null".into());
    format!(
        "(function(){{if(location.protocol!=='chrome-error:')return location.href;\
         var h={html};if(h!==null){{document.open();document.write(h);document.close()}}\
         return ''}})()"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dns_failure_is_ours_and_unknown_is_not() {
        let f = failure(COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED).unwrap();
        assert_eq!(f.code, "ERR_NAME_NOT_RESOLVED");
        assert!(f.search);
        assert!(failure(COREWEBVIEW2_WEB_ERROR_STATUS(0)).is_none());
    }

    #[test]
    fn address_is_escaped_in_the_page() {
        let f = failure(COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED).unwrap();
        let html = page_html("http://<img src=x>/\"", &f);
        assert!(!html.contains("<img src=x>"));
    }
}
