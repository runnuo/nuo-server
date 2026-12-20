use super::*;
#[test]
fn project_transcript_for_wire_strips_heavy_provider_meta_and_image_pixels() {
    let mut msg = nuo_protocol::Message::new(nuo_protocol::Role::User, "see screenshot")
        .with_images(vec![nuo_protocol::ImagePart {
            mime: "image/png".to_string(),
            data: "A".repeat(4096),
        }]);
    let mut meta = serde_json::Map::new();
    meta.insert(
        "signature".to_string(),
        serde_json::Value::String("S".repeat(4096)),
    );
    msg.provider_meta = Some(meta);

    let projected = project_transcript_for_wire(vec![msg]);
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0].content, "see screenshot");
    assert!(projected[0].provider_meta.is_none());
    let images = projected[0]
        .images
        .as_ref()
        .expect("image metadata preserved");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime, "image/png");
    assert!(images[0].data.is_empty());
}

#[test]
fn attach_sync_buffer_is_latest_value_and_non_destructive() {
    let mut buf = AttachSyncBuffer::new();
    assert!(buf.is_empty());
    assert_eq!(buf.len(), 0);

    let keys1 = AgentResponse::ProviderKeys(vec![("openai".to_string(), true)]);
    buf.observe(&keys1);
    assert_eq!(buf.len(), 1);

    // Snapshot is non-destructive (calling it repeatedly does not drain)
    let snap1 = buf.snapshot();
    assert_eq!(snap1.len(), 1);
    let snap2 = buf.snapshot();
    assert_eq!(snap2.len(), 1);

    // Observe multiple turns of ContextTokens
    for i in 1..=10 {
        let tokens = AgentResponse::Round {
            thread_id: "s1".to_string(),
            scope: nuo_protocol::RoundScope::Session {
                event: nuo_protocol::RoundEvent::ContextTokens(
                    nuo_protocol::ContextTokenSnapshot::new(
                        i * 100,
                        nuo_protocol::ContextTokenSource::Projection,
                    ),
                ),
            },
        };
        buf.observe(&tokens);
    }

    // Buffer length has at most keys + context tokens = 2
    assert_eq!(buf.len(), 2);

    // Later update to keys overwrites rather than growing unbounded
    let keys2 = AgentResponse::ProviderKeys(vec![("anthropic".to_string(), true)]);
    buf.observe(&keys2);
    assert_eq!(buf.len(), 2);
    let snap3 = buf.snapshot();
    assert_eq!(snap3.len(), 2);
    match &snap3[0] {
        AgentResponse::ProviderKeys(s) => {
            assert_eq!(s, &vec![("anthropic".to_string(), true)])
        }
        _ => panic!("expected ProviderKeys"),
    }
}
