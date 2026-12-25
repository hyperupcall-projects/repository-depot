//! GitHub API access (GraphQL).

pub mod sync;

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

const GRAPHQL_URL: &str = "https://api.github.com/graphql";

pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("repository-depot/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .context("couldn't create the HTTP client")
}

#[derive(Debug, Clone, Deserialize)]
pub struct Viewer {
    pub login: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimit {
    pub limit: u64,
    pub remaining: u64,
    pub reset_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
struct GraphqlResponse<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
}

pub async fn graphql<T: DeserializeOwned>(
    http: &reqwest::Client,
    token: &str,
    query: &str,
    variables: serde_json::Value,
) -> Result<T> {
    let (data, warnings) = graphql_with_warnings(http, token, query, variables).await?;
    if !warnings.is_empty() {
        tracing::warn!(
            "GitHub returned partial data with errors: {}",
            warnings.join("; ")
        );
    }
    Ok(data)
}

/// Like [`graphql`], but also returns the errors GitHub sent alongside partial data
/// (e.g. orgs whose SAML single sign-on the token isn't authorized for).
pub async fn graphql_with_warnings<T: DeserializeOwned>(
    http: &reqwest::Client,
    token: &str,
    query: &str,
    variables: serde_json::Value,
) -> Result<(T, Vec<String>)> {
    let response = http
        .post(GRAPHQL_URL)
        .bearer_auth(token)
        .json(&serde_json::json!({ "query": query, "variables": variables }))
        .send()
        .await
        .context("couldn't reach GitHub")?;

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED {
        bail!("GitHub rejected the token (401 Unauthorized). It may be expired or revoked.");
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        bail!("GitHub returned {status}: {}", first_chars(&body, 300));
    }

    let body: GraphqlResponse<T> = response
        .json()
        .await
        .context("GitHub sent a response this app doesn't understand")?;
    let messages: Vec<String> = body.errors.into_iter().map(|e| e.message).collect();
    match body.data {
        Some(data) => Ok((data, messages)),
        None if !messages.is_empty() => {
            Err(anyhow!("GitHub returned an error: {}", messages.join("; ")))
        }
        None => Err(anyhow!("GitHub returned no data")),
    }
}

/// Who the token belongs to, plus the current API budget.
pub async fn whoami(http: &reqwest::Client, token: &str) -> Result<(Viewer, RateLimit)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Data {
        viewer: Viewer,
        rate_limit: RateLimit,
    }
    let data: Data = graphql(
        http,
        token,
        "query { viewer { login name } rateLimit { limit remaining resetAt } }",
        serde_json::json!({}),
    )
    .await?;
    Ok((data.viewer, data.rate_limit))
}

/// Organizations the signed-in user can create repositories in.
pub async fn repository_organizations(
    http: &reqwest::Client,
    token: &str,
    account: &str,
) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Data {
        viewer: Memberships,
    }
    #[derive(Deserialize)]
    struct Memberships {
        login: String,
        organizations: OrganizationPage,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OrganizationPage {
        page_info: PageInfo,
        nodes: Vec<Option<Organization>>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Organization {
        login: String,
        viewer_can_create_repositories: bool,
    }

    let mut cursor: Option<String> = None;
    let mut organizations = Vec::new();
    loop {
        let data: Data = graphql(
            http,
            token,
            "query($cursor: String) {
                viewer {
                    login
                    organizations(first: 100, after: $cursor) {
                        nodes { login viewerCanCreateRepositories }
                        pageInfo { hasNextPage endCursor }
                    }
                }
            }",
            serde_json::json!({ "cursor": cursor }),
        )
        .await?;
        if !data.viewer.login.eq_ignore_ascii_case(account) {
            bail!("The GitHub account changed. Check your sign-in in Settings.");
        }
        let page = data.viewer.organizations;
        organizations.extend(
            page.nodes
                .into_iter()
                .flatten()
                .filter(|org| org.viewer_can_create_repositories)
                .map(|org| org.login),
        );
        if !page.page_info.has_next_page {
            break;
        }
        let next = page.page_info.end_cursor;
        if next.is_none() || next == cursor {
            bail!("GitHub couldn't continue listing organizations.");
        }
        cursor = next;
    }
    organizations.sort_by_key(|login| login.to_ascii_lowercase());
    organizations.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    Ok(organizations)
}

fn first_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((i, _)) => &text[..i],
        None => text,
    }
}
