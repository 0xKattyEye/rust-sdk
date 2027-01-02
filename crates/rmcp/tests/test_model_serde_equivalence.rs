#![allow(deprecated)]

use rmcp::model::{
    ContentBlock, ElicitRequest, ElicitRequestParams, InputRequest, ListRootsRequest, MetaObject,
    RequestMetaObject, ResourceContents, Skill, SkillFrontmatter, SkillResource, SkillResources,
    sha256_digest,
};
use serde_json::json;

#[test]
fn content_block_deserializes_all_variants_regardless_of_type_position() {
    let cases = [
        (
            r#"{"type":"text","text":"hello","_meta":{"k":"v"}}"#,
            r#"{"text":"hello","_meta":{"k":"v"},"type":"text"}"#,
        ),
        (
            r#"{"type":"image","data":"AAAA","mimeType":"image/png"}"#,
            r#"{"mimeType":"image/png","data":"AAAA","type":"image"}"#,
        ),
        (
            r#"{"type":"audio","data":"BBBB","mimeType":"audio/wav"}"#,
            r#"{"data":"BBBB","type":"audio","mimeType":"audio/wav"}"#,
        ),
        (
            r#"{"type":"resource","resource":{"uri":"file:///a.txt","text":"hi"}}"#,
            r#"{"resource":{"uri":"file:///a.txt","text":"hi"},"type":"resource"}"#,
        ),
        (
            r#"{"type":"resource_link","uri":"file:///b","name":"b","size":42}"#,
            r#"{"size":42,"name":"b","uri":"file:///b","type":"resource_link"}"#,
        ),
    ];

    for (canonical, reordered) in cases {
        let a: ContentBlock = serde_json::from_str(canonical).unwrap();
        let b: ContentBlock = serde_json::from_str(reordered).unwrap();
        assert_eq!(a, b, "canonical={canonical} reordered={reordered}");
        // `serde_json::from_value` iterates BTreeMap keys alphabetically (`_meta` before `type`).
        let val: serde_json::Value = serde_json::from_str(canonical).unwrap();
        let c: ContentBlock = serde_json::from_value(val).unwrap();
        assert_eq!(a, c, "from_value canonical={canonical}");
    }
}

#[test]
fn content_block_handles_escaped_type_and_unrelated_pre_type_fields() {
    let escaped = r#"{"\u0074ype":"text","text":"ok"}"#;
    let parsed: ContentBlock = serde_json::from_str(escaped).unwrap();
    assert_eq!(parsed, ContentBlock::text("ok"));

    // An unknown field for `text` appearing before `"type"` must be ignored,
    // matching derived `#[serde(tag = "type")]`.
    let unrelated = r#"{"uri":123,"type":"text","text":"ok"}"#;
    let parsed: ContentBlock = serde_json::from_str(unrelated).unwrap();
    assert_eq!(parsed, ContentBlock::text("ok"));
}

#[test]
fn content_block_rejects_missing_duplicate_and_invalid_fields() {
    assert!(serde_json::from_str::<ContentBlock>("{}").is_err());
    assert!(serde_json::from_str::<ContentBlock>(r#"{"type":"unknown","text":"x"}"#).is_err());
    assert!(serde_json::from_str::<ContentBlock>(r#"{"type":"text"}"#).is_err());
    assert!(serde_json::from_str::<ContentBlock>(r#"{"type":"text","text":null}"#).is_err());
    assert!(serde_json::from_str::<ContentBlock>(r#"{"text":null,"type":"text"}"#).is_err());
    assert!(
        serde_json::from_str::<ContentBlock>(r#"{"type":"text","text":"a","text":"b"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<ContentBlock>(r#"{"text":"a","type":"text","text":"b"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<ContentBlock>(r#"{"uri":123,"type":"resource_link","name":"x"}"#)
            .is_err()
    );
    assert!(serde_json::from_str::<ContentBlock>(r#"{"type":"image","data":"a"}"#).is_err());
}

#[test]
fn resource_contents_single_pass_matches_untagged_semantics() {
    let text: ResourceContents =
        serde_json::from_str(r#"{"text":"hi","mimeType":"text/plain","uri":"file:///a"}"#).unwrap();
    assert_eq!(text, ResourceContents::text("hi", "file:///a"));

    let blob: ResourceContents =
        serde_json::from_str(r#"{"blob":"AQID","uri":"file:///b"}"#).unwrap();
    assert_eq!(blob, ResourceContents::blob("AQID", "file:///b"));

    // When `text` is null, `TextResourceContents` fails and `BlobResourceContents` matches.
    let null_text_with_blob: ResourceContents =
        serde_json::from_str(r#"{"uri":"file:///c","text":null,"blob":"AQID"}"#).unwrap();
    assert_eq!(
        null_text_with_blob,
        ResourceContents::blob("AQID", "file:///c")
    );

    // When both `text` and `blob` are strings, `TextResourceContents` wins (untagged order).
    let both: ResourceContents =
        serde_json::from_str(r#"{"uri":"file:///d","blob":"AQID","text":"hi"}"#).unwrap();
    assert_eq!(
        both,
        ResourceContents::TextResourceContents {
            uri: "file:///d".into(),
            mime_type: None,
            text: "hi".into(),
            meta: None,
        }
    );

    assert!(serde_json::from_str::<ResourceContents>(r#"{"uri":"file:///e"}"#).is_err());
    assert!(serde_json::from_str::<ResourceContents>(r#"{"text":"hi"}"#).is_err());
    assert!(serde_json::from_str::<ResourceContents>(r#"{"blob":"AQID"}"#).is_err());
    assert!(
        serde_json::from_str::<ResourceContents>(
            r#"{"uri":"file:///a","uri":"file:///b","text":"x"}"#
        )
        .is_err()
    );
}

#[test]
fn input_request_single_pass_decode_and_wire_equality() {
    let elicit_json = json!({
        "method": "elicitation/create",
        "params": {
            "message": "Enter name",
            "requestedSchema": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }
        }
    });
    let reordered = json!({
        "params": {
            "message": "Enter name",
            "requestedSchema": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }
        },
        "method": "elicitation/create"
    });
    let a: InputRequest = serde_json::from_value(elicit_json.clone()).unwrap();
    let b: InputRequest = serde_json::from_value(reordered).unwrap();
    assert_eq!(a, b);

    let roots_plain: InputRequest =
        serde_json::from_value(json!({"method": "roots/list"})).unwrap();
    let roots_meta: InputRequest = serde_json::from_value(json!({
        "params": {"_meta": {"traceparent": "00-11-22-01"}},
        "method": "roots/list"
    }))
    .unwrap();
    assert_ne!(roots_plain, roots_meta);

    let mut roots_with_meta = ListRootsRequest::default();
    let mut meta = RequestMetaObject::new();
    meta.set_traceparent("00-11-22-01");
    roots_with_meta.extensions.insert(meta);
    assert_eq!(roots_meta, InputRequest::ListRoots(roots_with_meta));

    let sample_json = json!({
        "method": "sampling/createMessage",
        "params": {
            "messages": [{"role": "user", "content": {"type": "text", "text": "hi"}}],
            "maxTokens": 16,
            "_meta": {"progressToken": 7}
        }
    });
    let sample_reordered = json!({
        "params": {
            "messages": [{"role": "user", "content": {"type": "text", "text": "hi"}}],
            "maxTokens": 16,
            "_meta": {"progressToken": 7}
        },
        "method": "sampling/createMessage"
    });
    let s1: InputRequest = serde_json::from_value(sample_json).unwrap();
    let s2: InputRequest = serde_json::from_value(sample_reordered).unwrap();
    assert_eq!(s1, s2);

    // Cross-variant inequality
    assert_ne!(a, roots_plain);
    assert_ne!(s1, a);

    // Legacy MetaObject extension equivalence
    let mut r_legacy_a = ListRootsRequest::default();
    r_legacy_a
        .extensions
        .insert(MetaObject(json!({"x": 1}).as_object().unwrap().clone()));
    let mut r_legacy_b = ListRootsRequest::default();
    r_legacy_b
        .extensions
        .insert(MetaObject(json!({"x": 1}).as_object().unwrap().clone()));
    assert_eq!(
        InputRequest::ListRoots(r_legacy_a),
        InputRequest::ListRoots(r_legacy_b)
    );

    // Invalid method rejected
    assert!(serde_json::from_value::<InputRequest>(json!({"method": "ping"})).is_err());
    let _ = ElicitRequest::new(ElicitRequestParams::UrlElicitationParams {
        meta: None,
        message: "m".into(),
        url: "https://example.com".into(),
        elicitation_id: "id".into(),
    });
}

#[test]
fn skill_resources_and_validation_edge_cases() {
    let dyn_res: SkillResources = serde_json::from_str(r#""dynamic""#).unwrap();
    assert_eq!(dyn_res, SkillResources::Dynamic);
    assert!(serde_json::from_str::<SkillResources>(r#""other""#).is_err());
    let empty_files: SkillResources = serde_json::from_str("[]").unwrap();
    assert_eq!(empty_files, SkillResources::Files(vec![]));

    // Verify ASCII fast path matches NFKC semantics for all 128 ASCII chars.
    for byte in 0u8..=127 {
        let ch = byte as char;
        let name = format!("a{ch}b");
        let uri = format!("skill://acme/{name}/SKILL.md");
        let skill = Skill::new(
            &uri,
            SkillFrontmatter::new(&name, "desc"),
            SkillResources::Dynamic,
        );
        let expected_ok = (byte.is_ascii_lowercase() || byte.is_ascii_digit()) || byte == b'-';
        assert_eq!(
            skill.validate().is_ok(),
            expected_ok,
            "ASCII byte {byte:#04x} ({ch:?}) mismatch"
        );
    }

    // Length boundary 64 vs 65
    let ok64 = format!("a{}", "b".repeat(63));
    let bad65 = format!("a{}", "b".repeat(64));
    assert!(
        Skill::new(
            format!("skill://acme/{ok64}/SKILL.md"),
            SkillFrontmatter::new(&ok64, "d"),
            SkillResources::Dynamic,
        )
        .validate()
        .is_ok()
    );
    assert!(
        Skill::new(
            format!("skill://acme/{bad65}/SKILL.md"),
            SkillFrontmatter::new(&bad65, "d"),
            SkillResources::Dynamic,
        )
        .validate()
        .is_err()
    );

    // sha256_digest matches known vector
    assert_eq!(
        sha256_digest(b""),
        "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );

    // Manifest with normalized percent-encoding and dot segments
    let manifest_bytes = b"---\nname: demo\ndescription: d\n---\n";
    let digest = sha256_digest(manifest_bytes);
    let skill = Skill::new(
        "skill://acme/%64emo/SKILL.md",
        SkillFrontmatter::new("demo", "d"),
        SkillResources::Files(vec![
            SkillResource::new(
                "skill://acme/%64emo/SKILL.md",
                &digest,
                manifest_bytes.len() as u64,
            ),
            SkillResource::new("skill://acme/demo/sub/../a.txt", &digest, 1),
            SkillResource::new("skill://acme/demo/b%20file.txt", &digest, 1),
        ]),
    );
    assert!(skill.validate().is_ok());

    // Duplicate detection via normalized path
    let dup_skill = Skill::new(
        "skill://acme/demo/SKILL.md",
        SkillFrontmatter::new("demo", "d"),
        SkillResources::Files(vec![
            SkillResource::new(
                "skill://acme/demo/SKILL.md",
                &digest,
                manifest_bytes.len() as u64,
            ),
            SkillResource::new("skill://acme/demo/a.txt", &digest, 1),
            SkillResource::new("skill://acme/demo/sub/../a.txt", &digest, 1),
        ]),
    );
    assert!(dup_skill.validate().is_err());
}
