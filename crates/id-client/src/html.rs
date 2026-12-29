/// Minimal monochrome loopback HTML response after browser OAuth PKCE callback.
pub fn callback_html(app_title: &str, error_message: Option<&str>) -> String {
    let escaped_title = escape_html(app_title);
    let (heading, detail) = match error_message {
        None => (
            format!("Signed in to {escaped_title}"),
            "You can close this tab and return to the app.".to_string(),
        ),
        Some(err) => (
            format!("Could not complete {escaped_title} sign-in"),
            escape_html(err),
        ),
    };

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>{escaped_title}</title>
<style>
  :root {{ color-scheme: light dark; }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    min-height: 100vh;
    display: grid;
    place-items: center;
    padding: 24px;
    font-family: "Geist", -apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif;
    background: #ffffff;
    color: #09090b;
  }}
  @media (prefers-color-scheme: dark) {{
    body {{ background: #09090b; color: #fafafa; }}
    .card {{ background: #09090b; border-color: rgba(255, 255, 255, 0.14); }}
    p {{ color: #a1a1aa; }}
  }}
  .card {{
    width: 100%;
    max-width: 380px;
    padding: 28px 24px;
    border-radius: 8px;
    background: #ffffff;
    border: 1px solid #e4e4e7;
    text-align: center;
  }}
  h1 {{ margin: 0 0 8px; font-size: 16px; font-weight: 600; letter-spacing: -0.01em; }}
  p {{ margin: 0; font-size: 13px; line-height: 1.5; color: #52525b; }}
</style>
</head>
<body>
  <main class="card">
    <h1>{heading}</h1>
    <p>{detail}</p>
  </main>
</body>
</html>
"#
    )
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}
