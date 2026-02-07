#[macro_use]
extern crate rocket;

use rocket::http::Status;
use rocket::response::content::{RawHtml, RawText};
use rocket::response::status::Custom;
use std::fs;
use unpdf::{CleanupPreset, TableFallback};

use base64::Engine;
use pulldown_cmark::{Parser, html as md_html};

type ApiResult<T> = Result<T, Custom<String>>;

const HELP_TEXT: &str = "GET /?url=...&format=... url to convert to Markdown\nPOST /?format=... with body document encoded in base64 to convert to Markdown.\nBoth are also supported for /view (nicely rendered HTML instead of Markdown), supports title query parameter to set page title.";

#[get("/?<url>&<format>")]
async fn get_convert(url: Option<String>, format: Option<String>) -> ApiResult<RawText<String>> {
    let Some(url) = url else {
        return Ok(RawText(HELP_TEXT.to_string()));
    };

    let markdown = convert_from_url(&url, format.as_deref()).await?;
    Ok(RawText(markdown))
}

#[post("/?<format>", data = "<body>")]
async fn post_convert(format: Option<String>, body: String) -> ApiResult<RawText<String>> {
    if body.trim().is_empty() {
        return Ok(RawText(HELP_TEXT.to_string()));
    }

    let markdown = convert_from_base64(&body, format.as_deref())?;
    Ok(RawText(markdown))
}

#[get("/view?<url>&<format>&<title>")]
async fn get_view(
    url: Option<String>,
    format: Option<String>,
    title: Option<String>,
) -> ApiResult<RawHtml<String>> {
    let Some(url) = url else {
        let help_html = markdown_to_html(HELP_TEXT);
        return Ok(RawHtml(render_view(&help_html, title.as_deref())));
    };

    let markdown = convert_from_url(&url, format.as_deref()).await?;
    let rendered_html = markdown_to_html(&markdown);
    Ok(RawHtml(render_view(&rendered_html, title.as_deref())))
}

#[post("/view?<format>&<title>", data = "<body>")]
async fn post_view(
    format: Option<String>,
    title: Option<String>,
    body: String,
) -> ApiResult<RawHtml<String>> {
    if body.trim().is_empty() {
        let help_html = markdown_to_html(HELP_TEXT);
        return Ok(RawHtml(render_view(&help_html, title.as_deref())));
    }

    let markdown = convert_from_base64(&body, format.as_deref())?;
    let rendered_html = markdown_to_html(&markdown);
    Ok(RawHtml(render_view(&rendered_html, title.as_deref())))
}

#[launch]
fn rocket() -> _ {
    rocket::build().mount("/", routes![get_convert, post_convert, get_view, post_view])
}

fn markdown_to_html(md: &str) -> String {
    let re = regex::Regex::new(r"(?s)^---[\s\S]*?---\s*").unwrap();
    let md = re.replace(md, "");
    let parser = Parser::new(&md);
    let mut html_output = String::new();
    md_html::push_html(&mut html_output, parser);
    html_output
}

/// Escape a string for safe inclusion in an HTML attribute or text node.
fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn render_view(plainhtml: &str, title: Option<&str>) -> String {
    let template = include_str!("view.html");
    let title = title.unwrap_or("Document");
    template
        .replace("%%%plainhtml%%%", &plainhtml.replace('|', ""))
        .replace("%%%title%%%", &escape_html(title))
}

/// Only allow http:// and https:// URLs. Fetch the document, then convert.
async fn convert_from_url(url: &str, format: Option<&str>) -> ApiResult<String> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(Custom(
            Status::BadRequest,
            "Only http:// and https:// URLs are allowed".to_string(),
        ));
    }

    let response = reqwest::get(url)
        .await
        .map_err(|e| Custom(Status::BadGateway, format!("Failed to fetch URL: {}", e)))?;

    if !response.status().is_success() {
        return Err(Custom(
            Status::BadGateway,
            format!("Remote server returned status {}", response.status()),
        ));
    }

    let bytes = response.bytes().await.map_err(|e| {
        Custom(
            Status::BadGateway,
            format!("Failed to read response body: {}", e),
        )
    })?;

    let effective_format = format
        .map(|f| f.to_string())
        .or_else(|| extension_from_url(url));

    convert_bytes(bytes.to_vec(), effective_format.as_deref())
        .map_err(|e| Custom(Status::InternalServerError, e))
}

fn extension_from_url(url: &str) -> Option<String> {
    let without_query = url.split('?').next()?;
    let without_fragment = without_query.split('#').next()?;
    let filename = without_fragment.rsplit('/').next()?;
    let ext = filename.rsplit('.').next()?;
    if ext == filename {
        return None;
    }
    Some(ext.to_lowercase())
}

fn convert_from_base64(body: &str, format: Option<&str>) -> ApiResult<String> {
    let bytes = decode_base64(body).map_err(|e| Custom(Status::BadRequest, e))?;
    convert_bytes(bytes, format).map_err(|e| Custom(Status::InternalServerError, e))
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&cleaned)
        .map_err(|e| format!("Invalid base64: {}", e))
}

fn convert_bytes(bytes: Vec<u8>, format: Option<&str>) -> Result<String, String> {
    let fmt = format.unwrap_or("").to_lowercase();

    if fmt == "html" || fmt == "htm" {
        let html = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        return html_to_markdown_rs::convert(&html, None).map_err(|e| e.to_string());
    }

    if fmt == "pdf" || bytes.starts_with(b"%PDF") {
        let doc = unpdf::parse_bytes(&bytes).map_err(|e| format!("PDF parse error: {}", e))?;
        let options = unpdf::RenderOptions::new()
            .with_frontmatter(true)
            .with_table_fallback(TableFallback::Html)
            .with_cleanup_preset(CleanupPreset::Standard)
            .with_max_heading(3)
            .with_line_breaks(true)
            .with_stats(false);
        return unpdf::render::to_markdown(&doc, &options)
            .map_err(|e| format!("PDF render error: {}", e));
    }

    let ext = if fmt.is_empty() {
        "bin".to_string()
    } else {
        fmt.clone()
    };

    let mut path = std::env::temp_dir();
    path.push(format!("md.{}", ext));

    fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    let result = markdownify::convert(path.as_path()).map_err(|e| e.to_string());
    let _ = fs::remove_file(&path);
    result
}
