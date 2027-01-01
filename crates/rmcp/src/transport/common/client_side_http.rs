//! Helpers shared by the built-in Streamable HTTP clients.

use std::borrow::Cow;

use bytes::Bytes;
use futures::{Stream, TryStreamExt};
use http::StatusCode;

use crate::{
    model::{ClientJsonRpcMessage, ClientRequest, ErrorData, ServerJsonRpcMessage},
    transport::{
        common::http_header::{
            HEADER_LAST_EVENT_ID, HEADER_MCP_PROTOCOL_VERSION, HEADER_SESSION_ID,
        },
        streamable_http_client::{StreamableHttpError, StreamableHttpPostResponse},
    },
};

/// Compare the media-type essence of a `Content-Type` value against `expected`.
///
/// Media types are case-insensitive (RFC 9110) and parameters such as
/// `; charset=utf-8` do not change the type, so a byte-prefix check rejects
/// valid responses such as `Application/JSON`.
pub(super) fn media_type_is(value: &[u8], expected: &str) -> bool {
    value
        .split(|byte| *byte == b';')
        .next()
        .and_then(|essence| std::str::from_utf8(essence).ok())
        .is_some_and(|essence| {
            essence
                .trim_matches([' ', '\t'])
                .eq_ignore_ascii_case(expected)
        })
}

/// Count bytes before retaining them; a length hint can reject a body early,
/// but never replaces the streamed check or determines allocation size.
pub(super) async fn read_bounded_body<S, E>(
    stream: S,
    content_length: Option<u64>,
    max_size: usize,
) -> Result<Vec<u8>, StreamableHttpError<E>>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    if content_length.is_some_and(|length| length > max_size as u64) {
        return Err(StreamableHttpError::ResponseBodyTooLarge { max_size });
    }

    futures::pin_mut!(stream);
    let mut body = Vec::new();
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(StreamableHttpError::Client)?
    {
        if chunk.len() > max_size - body.len() {
            return Err(StreamableHttpError::ResponseBodyTooLarge { max_size });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Read at most `max_size` bytes for a diagnostic, dropping the rest of the stream.
///
/// Unlike a protocol message, a diagnostic need not be complete. Stop as soon as
/// the prefix is full, without polling for another chunk or EOF. `Content-Length`
/// is not consulted: an oversized declaration must not discard a useful prefix.
/// The returned bytes must never be parsed as a complete JSON-RPC message.
pub(super) async fn read_truncated_body<S, E>(
    stream: S,
    max_size: usize,
) -> Result<Vec<u8>, StreamableHttpError<E>>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::error::Error + Send + Sync + 'static,
{
    let mut body = Vec::new();
    futures::pin_mut!(stream);
    while body.len() < max_size {
        let Some(chunk) = stream
            .try_next()
            .await
            .map_err(StreamableHttpError::Client)?
        else {
            break;
        };
        let count = chunk.len().min(max_size - body.len());
        body.extend_from_slice(&chunk[..count]);
    }
    Ok(body)
}

/// Reserved headers that must not be overridden by user-supplied custom headers.
/// `MCP-Protocol-Version` is in this list but is allowed through because the worker
/// injects it after initialization.
const RESERVED_HEADERS: &[&str] = &[
    "accept",
    HEADER_SESSION_ID,
    HEADER_MCP_PROTOCOL_VERSION, // allowed through by validate_custom_header; worker injects it post-init
    HEADER_LAST_EVENT_ID,
];

/// Checks whether a custom header name is allowed.
/// Returns `Ok(())` if allowed, `Err(name)` if rejected as reserved.
/// `MCP-Protocol-Version` is reserved but allowed through (the worker injects it post-init).
pub(super) fn validate_custom_header(name: &http::HeaderName) -> Result<(), String> {
    if RESERVED_HEADERS
        .iter()
        .any(|&r| name.as_str().eq_ignore_ascii_case(r))
    {
        if name
            .as_str()
            .eq_ignore_ascii_case(HEADER_MCP_PROTOCOL_VERSION)
        {
            return Ok(());
        }
        return Err(name.to_string());
    }
    Ok(())
}

fn is_ows(c: char) -> bool {
    matches!(c, ' ' | '\t')
}

/// RFC 9110 §5.6.2 token character.
fn is_tchar(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
        )
}

/// Splits a leading RFC 9110 `token` (`1*tchar`) from `input`.
fn split_token(input: &str) -> Option<(&str, &str)> {
    let end = input.find(|c: char| !is_tchar(c)).unwrap_or(input.len());
    (end > 0).then(|| (&input[..end], &input[end..]))
}

/// Parses the body of an RFC 9110 quoted-string right after the opening `"`,
/// returning `(unescaped_value, remaining_after_closing_quote)`.
fn parse_quoted_string(input: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = input.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, &input[idx + 1..])),
            '\\' => {
                let (_, escaped) = chars.next()?;
                out.push(escaped);
            }
            _ => out.push(ch),
        }
    }
    None
}

/// Advances past the next comma outside a quoted-string, returning the slice after it.
fn skip_to_next_comma_outside_quotes(input: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in input.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else {
            match ch {
                '"' => in_quotes = true,
                ',' => return &input[idx + 1..],
                _ => {}
            }
        }
    }
    ""
}

/// Returns `true` when `input` starts with `token BWS "="` (an `auth-param`
/// rather than a new challenge's `auth-scheme` or `token68`).
fn starts_with_auth_param(input: &str) -> bool {
    let Some((_, after_name)) = split_token(input.trim_start_matches(is_ows)) else {
        return false;
    };
    let before_eq = after_name.trim_start_matches(is_ows);
    before_eq
        .strip_prefix('=')
        .is_some_and(|after_eq| !after_eq.starts_with('='))
}

/// Extracts the `scope=` parameter from a `WWW-Authenticate` header value.
/// Handles both quoted (`scope="files:read files:write"`) and unquoted (`scope=read:data`) forms.
pub(super) fn extract_scope_from_header(header: &str) -> Option<String> {
    let mut rest = header.trim_matches(is_ows);

    while !rest.is_empty() {
        // Skip empty list elements and OWS before a challenge (RFC 9110 §5.6.1.2).
        rest = rest.trim_start_matches(|c: char| c == ',' || is_ows(c));
        let Some((scheme, after_scheme)) = split_token(rest) else {
            break;
        };
        let had_ws = after_scheme.starts_with(is_ows);
        rest = after_scheme.trim_start_matches(is_ows);
        if rest.is_empty() {
            break;
        }
        if !had_ws {
            if let Some(after_comma) = rest.strip_prefix(',') {
                rest = after_comma;
                continue;
            }
            rest = skip_to_next_comma_outside_quotes(rest);
            continue;
        }

        let is_bearer = scheme.eq_ignore_ascii_case("bearer");
        let mut found_scope: Option<Option<String>> = None;

        while !rest.is_empty() {
            let checkpoint = rest;
            let Some((name, after_name)) = split_token(rest) else {
                if let Some(after_comma) = rest.strip_prefix(',') {
                    rest = after_comma.trim_start_matches(is_ows);
                    continue;
                }
                rest = skip_to_next_comma_outside_quotes(rest);
                break;
            };

            let before_eq = after_name.trim_start_matches(is_ows);
            if let Some(after_eq) = before_eq.strip_prefix('=') {
                if after_eq.starts_with('=') {
                    // `token68` trailing `=` padding rather than an `auth-param`.
                    rest = skip_to_next_comma_outside_quotes(after_eq);
                    break;
                }
                let value_start = after_eq.trim_start_matches(is_ows);
                let (value, after_value) = if let Some(quoted) = value_start.strip_prefix('"') {
                    let Some((unescaped, after_quote)) = parse_quoted_string(quoted) else {
                        rest = "";
                        break;
                    };
                    (Some(unescaped), after_quote)
                } else {
                    let end = value_start
                        .find(|c: char| c == ',' || c == ';' || c.is_whitespace())
                        .unwrap_or(value_start.len());
                    let value = (end > 0).then(|| value_start[..end].to_string());
                    (value, &value_start[end..])
                };
                if is_bearer && found_scope.is_none() && name.eq_ignore_ascii_case("scope") {
                    found_scope = Some(value.filter(|v| !v.is_empty()));
                }
                rest = after_value.trim_start_matches(is_ows);
                if let Some(after_comma) = rest.strip_prefix(',') {
                    rest = after_comma.trim_start_matches(|c: char| c == ',' || is_ows(c));
                    if rest.is_empty() || !starts_with_auth_param(rest) {
                        break;
                    }
                } else if !rest.is_empty() {
                    break;
                }
            } else {
                rest = checkpoint;
                if is_bearer {
                    break;
                }
                rest = skip_to_next_comma_outside_quotes(rest);
            }
        }

        if let Some(scope) = found_scope {
            return scope;
        }
    }

    None
}

/// Bytes of an unusable JSON body kept in
/// [`StreamableHttpError::UnexpectedServerResponse`].
const JSON_RPC_BODY_PREVIEW_LEN: usize = 256;

/// Short, lossy view of a body that failed to parse as JSON-RPC.
fn json_rpc_body_preview(body: &[u8]) -> Cow<'static, str> {
    if body.is_empty() {
        return Cow::Borrowed("<empty>");
    }
    let lossy = String::from_utf8_lossy(body);
    if lossy.len() <= JSON_RPC_BODY_PREVIEW_LEN {
        return Cow::Owned(lossy.into_owned());
    }
    let mut end = JSON_RPC_BODY_PREVIEW_LEN;
    while end > 0 && !lossy.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(lossy[..end].to_owned())
}

/// Request-POST parse failure, including a body preview so empty / HTML / `{}`
/// are distinguishable from the serde diagnostic alone.
pub(super) fn json_rpc_parse_error_message(err: &serde_json::Error, body: &[u8]) -> String {
    format!(
        "could not parse JSON response as ServerJsonRpcMessage: {err}: {}",
        json_rpc_body_preview(body)
    )
}

/// Convert a sessionless discovery rejection into a response the lifecycle
/// layer can classify. The server's own JSON-RPC error is preserved so the
/// lifecycle can tell a modern rejection (retry at a supported version) from a
/// legacy one; `invalid_request` is synthesized only when the body has no error
/// to keep, as with an empty or plain-text 4xx from middleware.
///
/// The id is re-correlated because such middleware rejections cannot echo it
/// (the Python SDK sends the literal `"server-error"`); otherwise the lifecycle
/// discards the response as uncorrelated without classifying it.
///
/// Keep authentication failures and server errors on their original paths.
pub(super) fn legacy_discover_response(
    message: &ClientJsonRpcMessage,
    session_was_attached: bool,
    status: StatusCode,
    body: &str,
) -> Option<StreamableHttpPostResponse> {
    if session_was_attached
        || !status.is_client_error()
        || matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
    {
        return None;
    }

    let ClientJsonRpcMessage::Request(request) = message else {
        return None;
    };
    if !matches!(request.request, ClientRequest::DiscoverRequest(_)) {
        return None;
    }

    let error = match serde_json::from_str::<ServerJsonRpcMessage>(body) {
        Ok(ServerJsonRpcMessage::Error(error)) => error.error,
        _ => ErrorData::invalid_request(
            format!("server/discover rejected with HTTP {status}: {body}"),
            None,
        ),
    };
    Some(StreamableHttpPostResponse::Json(
        ServerJsonRpcMessage::error(error, Some(request.id.clone())),
        None,
    ))
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use futures::stream;
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(None)]
    #[case(Some(8))]
    #[tokio::test]
    async fn accepts_exact_limit_across_chunks(#[case] length: Option<u64>) {
        let chunks = ["abcd", "", "efgh"].map(|chunk| Ok::<_, io::Error>(Bytes::from(chunk)));
        let body = read_bounded_body(stream::iter(chunks), length, 8)
            .await
            .unwrap();
        assert_eq!(body, b"abcdefgh");
    }

    #[rstest]
    #[case(None)]
    #[case(Some(1))]
    #[tokio::test]
    async fn counts_bytes_even_with_a_small_length_hint(#[case] length: Option<u64>) {
        let chunks = ["abcd", "efgh"].map(|chunk| Ok::<_, io::Error>(Bytes::from(chunk)));
        let error = read_bounded_body(stream::iter(chunks), length, 7)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            StreamableHttpError::ResponseBodyTooLarge { max_size: 7 }
        ));
    }

    #[tokio::test]
    async fn oversized_length_does_not_poll_the_body() {
        let stream = stream::poll_fn::<Result<Bytes, io::Error>, _>(|_| {
            panic!("an oversized Content-Length must be rejected before polling")
        });
        let error = read_bounded_body(stream, Some(u64::MAX), 8)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            StreamableHttpError::ResponseBodyTooLarge { max_size: 8 }
        ));
    }

    #[tokio::test]
    async fn overflowing_chunk_does_not_poll_again() {
        let first = stream::once(async { Ok::<_, io::Error>(Bytes::from_static(b"too large")) });
        let rest = stream::poll_fn::<Result<Bytes, io::Error>, _>(|_| {
            panic!("must stop reading as soon as the limit is crossed")
        });
        let error = read_bounded_body(futures::StreamExt::chain(first, rest), None, 8)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            StreamableHttpError::ResponseBodyTooLarge { max_size: 8 }
        ));
    }

    #[tokio::test]
    async fn preserves_body_read_errors() {
        let stream = stream::iter([Err::<Bytes, _>(io::Error::other("body read failed"))]);
        let error = read_bounded_body(stream, None, 8).await.unwrap_err();
        assert!(matches!(error, StreamableHttpError::Client(_)));
    }

    #[tokio::test]
    async fn accepts_empty_body_with_zero_limit() {
        let stream = stream::empty::<Result<Bytes, io::Error>>();
        assert!(
            read_bounded_body(stream, Some(0), 0)
                .await
                .unwrap()
                .is_empty()
        );
        let stream = stream::iter([Ok::<_, io::Error>(Bytes::from_static(b"x"))]);
        assert!(matches!(
            read_bounded_body(stream, None, 0).await,
            Err(StreamableHttpError::ResponseBodyTooLarge { max_size: 0 })
        ));
    }

    #[tokio::test]
    async fn truncated_body_keeps_short_bodies_complete() {
        let stream = stream::iter([
            Ok::<_, io::Error>(Bytes::from_static(b"ab")),
            Ok(Bytes::from_static(b"c")),
        ]);
        assert_eq!(read_truncated_body(stream, 4).await.unwrap(), b"abc");
    }

    #[tokio::test]
    async fn truncated_body_stops_at_exact_limit_without_polling_for_eof() {
        let stream = futures::StreamExt::chain(
            stream::iter([
                Ok::<_, io::Error>(Bytes::from_static(b"ab")),
                Ok(Bytes::from_static(b"cd")),
            ]),
            stream::poll_fn(|_| panic!("a full diagnostic prefix must not poll for EOF")),
        );
        assert_eq!(read_truncated_body(stream, 4).await.unwrap(), b"abcd");
    }

    #[tokio::test]
    async fn truncated_body_stops_in_the_middle_of_an_oversized_chunk() {
        let polls = Arc::new(AtomicUsize::new(0));
        let count = polls.clone();
        let stream = stream::poll_fn(move |_| {
            assert!(
                count.fetch_add(1, Ordering::SeqCst) < 2,
                "must not drain the body"
            );
            std::task::Poll::Ready(Some(Ok::<_, io::Error>(Bytes::from_static(b"abc"))))
        });
        assert_eq!(read_truncated_body(stream, 4).await.unwrap(), b"abca");
        assert_eq!(polls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn truncated_body_zero_limit_does_not_poll() {
        let stream = stream::poll_fn(|_| -> std::task::Poll<Option<Result<Bytes, io::Error>>> {
            panic!("zero diagnostic limit must not read the body")
        });
        assert!(read_truncated_body(stream, 0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn truncated_body_preserves_io_errors_before_the_limit() {
        let stream = stream::iter([
            Ok(Bytes::from_static(b"a")),
            Err(io::Error::other("read failed")),
        ]);
        assert!(matches!(
            read_truncated_body(stream, 4).await,
            Err(StreamableHttpError::Client(_))
        ));
    }

    #[tokio::test]
    async fn truncated_body_counts_bytes_not_utf8_characters() {
        let stream = stream::iter([Ok::<_, io::Error>(Bytes::from_static("é".as_bytes()))]);
        assert_eq!(read_truncated_body(stream, 1).await.unwrap(), [0xc3]);
    }

    #[rstest]
    #[case(b"application/json")]
    #[case(b"Application/JSON")]
    #[case(b"APPLICATION/JSON; charset=utf-8")]
    #[case(b" application/json ")]
    fn media_type_is_case_insensitive_and_ignores_parameters(#[case] value: &[u8]) {
        assert!(media_type_is(value, "application/json"));
        assert!(!media_type_is(value, "text/event-stream"));
    }

    #[rstest]
    #[case(b"TEXT/EVENT-STREAM;charset=UTF-8", "text/event-stream", true)]
    #[case(b"application/jsonx", "application/json", false)]
    #[case(b"application/json-patch+json", "application/json", false)]
    #[case(b"application/json;", "application/json", true)]
    #[case(b"", "application/json", false)]
    fn media_type_is_matches_the_essence_only(
        #[case] value: &[u8],
        #[case] expected: &str,
        #[case] matches: bool,
    ) {
        assert_eq!(media_type_is(value, expected), matches);
    }

    #[test]
    fn extract_scope_quoted() {
        let header = r#"Bearer error="insufficient_scope", scope="files:read files:write""#;
        assert_eq!(
            extract_scope_from_header(header),
            Some("files:read files:write".to_string())
        );
    }

    #[test]
    fn extract_scope_unquoted() {
        let header = r#"Bearer scope=read:data, error="insufficient_scope""#;
        assert_eq!(
            extract_scope_from_header(header),
            Some("read:data".to_string())
        );
    }

    #[test]
    fn extract_scope_missing() {
        let header = r#"Bearer error="invalid_token""#;
        assert_eq!(extract_scope_from_header(header), None);
    }

    #[test]
    fn extract_scope_empty_header() {
        assert_eq!(extract_scope_from_header("Bearer"), None);
    }

    #[test]
    fn extract_scope_ignores_scope_inside_quoted_parameter_values() {
        let header = r#"Bearer error="insufficient_scope", error_description="missing scope=admin", scope="files:read""#;
        assert_eq!(
            extract_scope_from_header(header),
            Some("files:read".to_string())
        );

        let without_scope =
            r#"Bearer error="invalid_token", error_description="requires scope=admin""#;
        assert_eq!(extract_scope_from_header(without_scope), None);

        let in_realm = r#"Bearer realm="https://example.com/?scope=bad", scope="files:read""#;
        assert_eq!(
            extract_scope_from_header(in_realm),
            Some("files:read".to_string())
        );
    }

    #[test]
    fn extract_scope_ignores_parameter_name_suffixes() {
        let header = r#"Bearer resource_scope="other", scope="files:read""#;
        assert_eq!(
            extract_scope_from_header(header),
            Some("files:read".to_string())
        );

        let only_suffix = r#"Bearer resource_scope="other""#;
        assert_eq!(extract_scope_from_header(only_suffix), None);
    }

    #[test]
    fn extract_scope_handles_escaped_quotes_and_multiple_challenges() {
        let escaped = r#"Bearer scope="files:\"special\" files:read", error="insufficient_scope""#;
        assert_eq!(
            extract_scope_from_header(escaped),
            Some(r#"files:"special" files:read"#.to_string())
        );

        let multi = r#"Basic realm="a, Bearer scope=bad", Bearer error="insufficient_scope", scope="files:read files:write""#;
        assert_eq!(
            extract_scope_from_header(multi),
            Some("files:read files:write".to_string())
        );

        let non_bearer_only = r#"Basic scope="not-bearer""#;
        assert_eq!(extract_scope_from_header(non_bearer_only), None);

        let token68 = r#"Bearer abc==, Bearer scope="files:read""#;
        assert_eq!(
            extract_scope_from_header(token68),
            Some("files:read".to_string())
        );

        let bws_and_case = r#"BEARER SCOPE = "files:read""#;
        assert_eq!(
            extract_scope_from_header(bws_and_case),
            Some("files:read".to_string())
        );

        assert_eq!(
            extract_scope_from_header(r#"Bearer error="insufficient_scope", scope="""#),
            None
        );
        assert_eq!(
            extract_scope_from_header(r#"Bearer error="unterminated, scope="files:read""#),
            None
        );
    }

    #[test]
    fn validate_rejects_reserved_accept() {
        let name = http::HeaderName::from_static("accept");
        assert!(validate_custom_header(&name).is_err());
    }

    #[test]
    fn validate_rejects_reserved_session_id() {
        let name = http::HeaderName::from_static("mcp-session-id");
        assert!(validate_custom_header(&name).is_err());
    }

    #[test]
    fn validate_allows_mcp_protocol_version() {
        let name = http::HeaderName::from_static("mcp-protocol-version");
        assert!(validate_custom_header(&name).is_ok());
    }

    #[test]
    fn validate_allows_custom_header() {
        let name = http::HeaderName::from_static("x-custom");
        assert!(validate_custom_header(&name).is_ok());
    }

    #[test]
    fn json_rpc_body_preview_empty_html_and_object() {
        assert_eq!(json_rpc_body_preview(b""), "<empty>");
        assert_eq!(json_rpc_body_preview(b"{}"), "{}");
        assert_eq!(
            json_rpc_body_preview(b"<html>not json</html>"),
            "<html>not json</html>"
        );
    }

    #[test]
    fn json_rpc_body_preview_truncates_long_bodies() {
        let long = vec![b'x'; JSON_RPC_BODY_PREVIEW_LEN + 40];
        let preview = json_rpc_body_preview(&long);
        assert_eq!(preview.len(), JSON_RPC_BODY_PREVIEW_LEN);
        assert!(preview.chars().all(|c| c == 'x'));
    }

    #[test]
    fn json_rpc_parse_error_message_includes_preview() {
        let err = serde_json::from_slice::<ServerJsonRpcMessage>(b"{}").unwrap_err();
        let msg = json_rpc_parse_error_message(&err, b"{}");
        assert!(msg.contains("could not parse JSON response as ServerJsonRpcMessage"));
        assert!(msg.contains("{}"), "missing body preview: {msg}");
    }
}
