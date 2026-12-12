use super::*;

fn endpoint() -> (Endpoint, DeviceId) {
    let id = Identity::generate().unwrap();
    let ep = Endpoint::bind(&id, 0, &TransportOptions::default()).unwrap();
    (ep, id.device_id())
}

fn loopback(ep: &Endpoint) -> SocketAddr {
    SocketAddr::new(
        "127.0.0.1".parse().unwrap(),
        ep.local_addr().unwrap().port(),
    )
}

#[tokio::test]
async fn mutual_auth_identifies_both_peers_and_sas_matches() {
    let (server, server_id) = endpoint();
    let (client, client_id) = endpoint();
    let addr = loopback(&server);
    let srv = server.clone();
    let accept = tokio::spawn(async move {
        let inc = srv.accept().await.unwrap();
        let conn = srv.complete(inc).await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let mut buf = [0u8; 5];
        recv.read_exact(&mut buf).await.unwrap();
        send.write_all(&buf).await.unwrap();
        send.finish().unwrap();
        let _ = send.stopped().await;
        conn
    });
    let conn = client.connect(addr, Some(server_id)).await.unwrap();
    assert_eq!(conn.peer_id(), server_id);
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"hello").await.unwrap();
    send.finish().unwrap();
    let echo = recv.read_to_end(64).await.unwrap();
    assert_eq!(echo, b"hello");
    let server_side = accept.await.unwrap();
    assert_eq!(server_side.peer_id(), client_id);
    // A different attempt nonce yields an unrelated code (1e-6 collision chance).
    assert_ne!(
        conn.pairing_code(b"n1").unwrap(),
        conn.pairing_code(b"n2").unwrap()
    );
    // Both ends of the same TLS session derive the same pairing code.
    assert_eq!(
        conn.pairing_code(b"n1").unwrap(),
        server_side.pairing_code(b"n1").unwrap()
    );
}

#[tokio::test]
async fn sas_differs_between_sessions() {
    let (server, _) = endpoint();
    let (client, _) = endpoint();
    let addr = loopback(&server);
    let srv = server.clone();
    tokio::spawn(async move {
        while let Some(inc) = srv.accept().await {
            let _ = srv.complete(inc).await;
        }
    });
    let a = client
        .connect(addr, None)
        .await
        .unwrap()
        .pairing_code(b"n1")
        .unwrap();
    let b = client
        .connect(addr, None)
        .await
        .unwrap()
        .pairing_code(b"n1")
        .unwrap();
    // A relaying attacker necessarily runs two different TLS sessions.
    // (1 in 10^6 chance of a collision in this test.)
    assert_ne!(a, b);
}

#[tokio::test]
async fn unexpected_peer_is_rejected() {
    let (server, _) = endpoint();
    let (client, _) = endpoint();
    let addr = loopback(&server);
    let srv = server.clone();
    tokio::spawn(async move {
        while let Some(inc) = srv.accept().await {
            let _ = srv.complete(inc).await;
        }
    });
    let wrong = DeviceId::from_bytes([9; 32]);
    let err = client.connect(addr, Some(wrong)).await.unwrap_err();
    assert!(matches!(err, NetworkError::UnexpectedPeer { .. }), "{err}");
}

#[tokio::test]
async fn connect_to_nothing_times_out() {
    let id = Identity::generate().unwrap();
    let opts = TransportOptions {
        connect_timeout: Duration::from_millis(300),
        ..TransportOptions::default()
    };
    let client = Endpoint::bind(&id, 0, &opts).unwrap();
    // Bind a UDP socket that never answers.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let err = client
        .connect(silent.local_addr().unwrap(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, NetworkError::Timeout), "{err}");
}
