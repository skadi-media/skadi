//! Conditional library lists (SKADI-T-0808).
//!
//! `GET /movies`, `/series` and `/books` answer with an `ETag`, and with
//! `304 Not Modified` when the caller's `If-None-Match` names the list it
//! already has. The web app keeps each list in memory across navigation and
//! revalidates it this way, so an unchanged library costs no transfer, no
//! parse and no re-render.
//!
//! The tag is a hash of the serialised body **and of the member**: the lists
//! are policy-filtered, so two members never share a tag, even when their
//! lists happen to be the same. The body still decides "changed", so any
//! change the member can see (an item, a status, a policy that hides or shows
//! something) gives a new tag. `Vary: Authorization` and `Cache-Control:
//! private, no-cache` keep a shared or browser cache from handing one
//! member's list to another.

use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

use crate::household::Member;

/// The `ETag` of `body` as `member` sees it: a weak tag (the body may be
/// compressed on the way out), 128 bits of SHA-256 in hex.
#[must_use]
pub fn list_etag(member: &Member, body: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(member.id.as_bytes());
    h.update([0]);
    h.update(format!("{:?}", member.role).as_bytes());
    h.update([0]);
    // The policy too, as the risk note on SKADI-T-0808 asks: the body alone
    // already changes with what the policy filters, this makes the tag change
    // with the policy itself.
    h.update(serde_json::to_vec(&member.policy).unwrap_or_default());
    h.update([0]);
    h.update(body);
    let digest = h.finalize();
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("W/\"{hex}\"")
}

/// Whether an `If-None-Match` header value matches `etag` (weak comparison,
/// RFC 9110 §13.1.2): `*`, or any listed tag equal once `W/` is set aside.
#[must_use]
pub fn if_none_match_hits(if_none_match: &str, etag: &str) -> bool {
    let opaque = |t: &str| t.trim().trim_start_matches("W/").to_string();
    let want = opaque(etag);
    if_none_match
        .split(',')
        .map(str::trim)
        .any(|t| t == "*" || (!t.is_empty() && opaque(t) == want))
}

/// The response for a library list: `200` with the JSON body and its `ETag`,
/// or `304` with no body when the request's `If-None-Match` names it. `extra`
/// headers (the `x-total-count`) go on both.
pub fn conditional_json<T: serde::Serialize>(
    request: &HeaderMap,
    member: &Member,
    extra: &[(&'static str, String)],
    value: &T,
) -> Response {
    let body = match serde_json::to_vec(value) {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("serialise list: {e}"),
            )
                .into_response();
        }
    };
    let etag = list_etag(member, &body);
    let hit = request
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| if_none_match_hits(v, &etag));
    let mut resp = if hit {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            body,
        )
            .into_response()
    };
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    h.insert(header::VARY, HeaderValue::from_static("Authorization"));
    for (name, value) in extra {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(*name, v);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::{Policy, Role};

    fn member(id: &str, role: Role) -> Member {
        Member {
            id: id.into(),
            role,
            ..Member::open_mode_admin()
        }
    }

    #[test]
    fn the_same_body_for_the_same_member_gives_the_same_tag() {
        let m = member("a", Role::Admin);
        assert_eq!(list_etag(&m, b"[1,2]"), list_etag(&m, b"[1,2]"));
    }

    #[test]
    fn a_changed_body_gives_a_new_tag() {
        let m = member("a", Role::Admin);
        assert_ne!(list_etag(&m, b"[1,2]"), list_etag(&m, b"[1,2,3]"));
    }

    #[test]
    fn two_members_never_share_a_tag_even_for_the_same_body() {
        let a = member("a", Role::Admin);
        let b = member("b", Role::Admin);
        assert_ne!(list_etag(&a, b"[]"), list_etag(&b, b"[]"));
    }

    #[test]
    fn a_policy_change_gives_a_new_tag() {
        let a = member("a", Role::Kid);
        let mut b = a.clone();
        b.policy = Policy {
            blocked_genres: vec!["Horror".into()],
            ..Policy::default()
        };
        assert_ne!(list_etag(&a, b"[]"), list_etag(&b, b"[]"));
    }

    #[test]
    fn if_none_match_matches_weakly_lists_and_star() {
        let tag = "W/\"abc\"";
        assert!(if_none_match_hits("W/\"abc\"", tag));
        assert!(if_none_match_hits("\"abc\"", tag));
        assert!(if_none_match_hits("\"x\", W/\"abc\"", tag));
        assert!(if_none_match_hits("*", tag));
        assert!(!if_none_match_hits("W/\"abd\"", tag));
        assert!(!if_none_match_hits("", tag));
    }

    #[test]
    fn a_matching_request_gets_304_with_the_tag_and_no_body() {
        let m = member("a", Role::Admin);
        let value = vec![1, 2, 3];
        let first = conditional_json(
            &HeaderMap::new(),
            &m,
            &[("x-total-count", "3".into())],
            &value,
        );
        assert_eq!(first.status(), StatusCode::OK);
        let tag = first.headers()[header::ETAG].clone();
        assert_eq!(first.headers()["x-total-count"], "3");
        assert_eq!(first.headers()[header::VARY], "Authorization");

        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, tag.clone());
        let second = conditional_json(&req, &m, &[], &value);
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(second.headers()[header::ETAG], tag);

        // Another member presenting the first member's tag gets the full body.
        let other = member("b", Role::Admin);
        let third = conditional_json(&req, &other, &[], &value);
        assert_eq!(third.status(), StatusCode::OK);
    }
}
