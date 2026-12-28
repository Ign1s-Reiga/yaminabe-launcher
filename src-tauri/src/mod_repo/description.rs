use std::collections::HashSet;

use pulldown_cmark::{Options, Parser, html};
use reqwest::Client;
use yaminabe_launcher_shared::datamodels::DownloadSource;
use yaminabe_launcher_shared::error::Error;

use super::{curseforge, modrinth};

/// What the project's page on its site says about it, as HTML that is safe to show.
pub async fn project_description(source: &DownloadSource, api_key: &str, client: &Client) -> Result<String, Error> {
    match source {
        DownloadSource::CurseForge { project_id, .. } => {
            let page = curseforge::project_description(*project_id, api_key, client).await?;
            clean(&page, "https://www.curseforge.com")
        }
        DownloadSource::Modrinth { project_id, .. } => {
            let text = modrinth::project_description(project_id, client).await?;
            clean(&html_of(&text), "https://modrinth.com")
        }
        DownloadSource::Manual => Err(Error::Unsupported("a hand-added file has no project page".to_string())),
    }
}

/// Modrinth's pages are Markdown, which can also hold HTML.
fn html_of(markdown: &str) -> String {
    let mut page = String::new();
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    html::push_html(&mut page, Parser::new_ext(markdown, options));
    page
}

/// Anyone can write such a page, and a script in the launcher's window could use all
/// of its commands. Only harmless tags stay, and links to the web.
fn clean(page: &str, site: &str) -> Result<String, Error> {
    let site = ammonia::Url::parse(site).map_err(|e| Error::Invalid(e.to_string()))?;
    Ok(ammonia::Builder::default()
        .url_schemes(HashSet::from(["http", "https"]))
        .url_relative(ammonia::UrlRelative::RewriteWithBase(site))
        .clean(page)
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_cannot_run_anything_in_the_launcher() {
        let page = html_of(
            "# Pack\n\n<script>alert(1)</script><img src=\"https://a.b/c.png\" onerror=\"alert(1)\">\n\n\
             <iframe src=\"https://a.b\"></iframe>\n\n[bad](javascript:alert(1)) [file](file:///c:/x) [wiki](/mod/wiki)",
        );
        let page = clean(&page, "https://modrinth.com").unwrap();
        for bad in ["script", "alert", "onerror", "iframe", "file:"] {
            assert!(!page.contains(bad), "{bad} in {page}");
        }
        assert!(page.contains("<h1>Pack</h1>") && page.contains("src=\"https://a.b/c.png\""), "{page}");
        assert!(page.contains("href=\"https://modrinth.com/mod/wiki\""), "{page}");
    }
}
