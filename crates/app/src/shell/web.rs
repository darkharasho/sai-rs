//! Web tab helpers: titles for URLs, and the Mermaid page.

use sai_theme::Theme;

/// A tab title for a URL: its host (and port), without any `user:pass@`.
pub(super) fn url_title(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host: String = host.chars().take(40).collect();
    if host.is_empty() { "Web".into() } else { host }
}

/// A tab title for a URL an agent opened: host and path, without the scheme
/// or any `user:pass@`, cut to 40 chars.
pub(super) fn url_label(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{host}{path}").chars().take(40).collect()
}

/// A page that renders Mermaid in the theme's colours. Mermaid itself
/// comes from a CDN (bundling it would add megabytes to the binary); with
/// no network the page says so and shows the diagram's source.
pub(super) fn mermaid_page(code: &str, t: &Theme) -> String {
    use sai_theme::css;
    let escaped = code
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let (bg, fg, muted, accent, red) = (
        css(t.bg),
        css(t.fg),
        css(t.muted),
        css(t.accent),
        css(t.red),
    );
    let scheme = if t.is_dark { "dark" } else { "light" };
    let (raised, highlight, surface, line) =
        (css(t.raised), css(t.highlight), css(t.surface), css(t.line));
    format!(
        r##"<!doctype html><html><head><meta charset="utf-8">
<style>:root{{color-scheme:{scheme}}} html,body{{margin:0;background:{bg};color:{fg};font-family:"IBM Plex Sans",sans-serif}}
main{{padding:24px;display:flex;flex-direction:column;align-items:center;gap:12px}}
.note{{color:{muted};font:12px "Lilex",monospace}} .err{{color:{red};font:12px "Lilex",monospace;white-space:pre-wrap}}
pre.src{{align-self:stretch;margin:0;padding:12px;border:1px solid {line};background:{surface};color:{fg};font:12px "Lilex",monospace;white-space:pre-wrap}}</style>
<script type="module">
const main = document.querySelector("main");
const pre = document.querySelector("pre.mermaid");
function fallback(note, cls) {{
  pre.className = "src";
  const div = document.createElement("div");
  div.className = cls;
  div.textContent = note;
  main.insertBefore(div, pre);
}}
let mermaid;
try {{
  mermaid = (await import("https://cdn.jsdelivr.net/npm/mermaid@11/dist/mermaid.esm.min.mjs")).default;
}} catch (e) {{
  fallback("Mermaid couldn't load (it comes from cdn.jsdelivr.net; are you offline?). The diagram's source:", "note");
}}
if (mermaid) {{
  mermaid.initialize({{startOnLoad:false,theme:"base",themeVariables:{{
    background:"{bg}",primaryColor:"{raised}",primaryTextColor:"{fg}",primaryBorderColor:"{accent}",
    lineColor:"{muted}",secondaryColor:"{highlight}",tertiaryColor:"{surface}",fontFamily:"IBM Plex Sans, sans-serif"}}}});
  try {{ await mermaid.run({{nodes:[pre]}}); }}
  catch (e) {{ fallback(String(e), "err"); }}
}}
</script></head><body><main><pre class="mermaid">{escaped}</pre></main></body></html>"##
    )
}

#[cfg(test)]
mod tests {
    use super::{url_label, url_title};

    #[test]
    fn mermaid_page_takes_theme_colours() {
        let t = sai_theme::Theme::dark();
        let page = super::mermaid_page("graph TD; a-->b", &t);
        assert!(page.contains(&sai_theme::css(t.accent)));
        assert!(page.contains("a--&gt;b"));
        let light = sai_theme::Theme::light();
        let page = super::mermaid_page("graph TD; a-->b", &light);
        assert!(page.contains(&sai_theme::css(light.bg)));
        assert!(page.contains("color-scheme:light"));
    }

    #[test]
    fn url_title_is_the_host() {
        assert_eq!(url_title("https://example.com/a?b#c"), "example.com");
        assert_eq!(url_title("http://localhost:3000/"), "localhost:3000");
        assert_eq!(url_title("https://"), "Web");
    }

    #[test]
    fn url_label_keeps_path_drops_userinfo() {
        assert_eq!(url_label("https://example.com/a/b?c"), "example.com/a/b?c");
        assert_eq!(url_label("https://user:pass@host/p@x"), "host/p@x");
        assert_eq!(url_label("http://h"), "h");
    }

    #[test]
    fn url_title_drops_userinfo() {
        assert_eq!(url_title("https://user:pass@host/"), "host");
        assert_eq!(url_title("https://a@b:c@host.dev:8080/x"), "host.dev:8080");
        // An @ after the authority isn't userinfo.
        assert_eq!(url_title("https://host/path@x"), "host");
    }
}
