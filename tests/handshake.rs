use gateway_plugin_sdk::{
    CallContext, Frame, Handshake, Manifest, Message, PROTOCOL_VERSION, Stage,
    call::registration::Registration,
    client::{read_frame, write_frame},
};
use serde_json::json;
use std::process::Stdio;
use tokio::process::Command;

#[tokio::test]
async fn binary_registers_and_exits() {
    let manifest = Manifest::from_author_slice(include_bytes!("../plugin.json")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cpr-carpool-plus"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let handshake = Handshake {
        protocol_version: PROTOCOL_VERSION,
        artifact_sha256: "0".repeat(64),
        plugin_id: manifest.plugin_id().unwrap(),
        instance_id: "local".into(),
        generation: 1,
        incarnation: "run".into(),
        configuration: json!({}),
        contributes: manifest.contributes.clone(),
    };
    write_frame(&mut input, &Frame::control(Message::Hello { handshake }))
        .await
        .unwrap();
    assert!(
        matches!(read_frame(&mut output).await.unwrap().message,Message::Ready{protocol_version:PROTOCOL_VERSION,incarnation,..} if incarnation=="run")
    );
    let context = CallContext {
        request: None,
        call_id: 1,
        instance_id: "local".into(),
        generation: 1,
        incarnation: "run".into(),
        stage: Stage::Registration,
        timeout_ms: 2000,
        resource_stream: false,
        resource_scope_id: "register".into(),
        request_id: None,
        attempt_id: None,
        account_id: None,
        credential_revision: None,
    };
    write_frame(
        &mut input,
        &Frame::control(Message::Call {
            id: 1,
            method: "plugin.register".into(),
            context,
            params: json!({}),
        }),
    )
    .await
    .unwrap();
    let frame = read_frame(&mut output).await.unwrap();
    let Message::Result { id: 1, result } = frame.message else {
        panic!("registration failed")
    };
    assert!(frame.payload.is_empty());
    let registered: Registration = serde_json::from_value(result).unwrap();
    assert_eq!(registered.contributes, manifest.contributes);
    write_frame(&mut input, &Frame::control(Message::Shutdown))
        .await
        .unwrap();
    drop(input);
    assert!(child.wait().await.unwrap().success());
}
