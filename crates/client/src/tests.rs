use super::{
    HeaderValue, ServerAddress,
    address::{AddressError, Host, select},
    operator_client, rejection,
};
use std::{io, time::Duration};

#[test]
fn project_confirmation_requires_the_same_request_redirect_and_grant() {
    use super::*;
    let ready = json!({"project":{"request":"request-a","grant":"grant-a","pending":false}});
    assert!(
        ProjectApproval::from_response(ready.clone(), "request-a", true)
            .result
            .is_ok()
    );
    assert!(
        ProjectApproval::from_response(ready.clone(), "request-a", false)
            .result
            .is_err()
    );
    let changed = ProjectApproval::from_response(ready.clone(), "request-b", true);
    assert!(changed.result.unwrap_err().contains("request changed"));
    assert_eq!(changed.detail, ready);
    for project in [
        Value::Null,
        json!({"request":"request-a"}),
        json!({"request":"request-a","grant":42}),
        json!({"request":"request-a","grant":"grant-a","pending":true,"error":"Still copying"}),
    ] {
        let detail = json!({"project":project});
        let outcome = ProjectApproval::from_response(detail.clone(), "request-a", true);
        assert!(outcome.result.is_err());
        assert_eq!(outcome.detail, detail, "retain current evidence on failed confirmation");
    }
}
fn parse(value: &str) -> Result<ServerAddress, AddressError> {
    value.parse()
}
fn loopback(socket: &str) -> ServerAddress {
    ServerAddress::Loopback(socket.parse().unwrap())
}

#[test]
fn plain_http_is_accepted_only_for_loopback() {
    for (value, socket) in [
        ("http://127.0.0.1:8080", "127.0.0.1:8080"),
        ("http://127.0.0.1:8080/", "127.0.0.1:8080"),
        ("http://127.0.0.2:9000", "127.0.0.2:9000"),
        ("http://[::1]:8081", "[::1]:8081"),
        // The name is pinned to the IPv4 loopback the server binds.
        ("http://localhost:8080", "127.0.0.1:8080"),
        ("http://LOCALHOST", "127.0.0.1:80"),
    ] {
        assert_eq!(parse(value), Ok(loopback(socket)), "{value}");
    }
    for value in [
        "http://example.com",
        "http://desktop.tail1234.ts.net:8080",
        "http://100.64.0.7:8080",
        "http://192.168.1.10",
        "http://0.0.0.0:8080",
        "http://[::]:8080",
        "http://localhost.evil.test",
        "http://127.0.0.1.nip.io",
    ] {
        assert_eq!(parse(value), Err(AddressError::PlainHttpOffLoopback), "{value}");
    }
}

#[test]
fn any_other_host_needs_https() {
    assert_eq!(
        parse("https://Desktop.Tail1234.ts.net"),
        Ok(ServerAddress::Tls {
            host: Host::Name("desktop.tail1234.ts.net".into()),
            port: 443
        })
    );
    let tls = parse("https://100.64.0.7:8443").unwrap();
    assert_eq!(
        tls,
        ServerAddress::Tls {
            host: Host::Ip("100.64.0.7".parse().unwrap()),
            port: 8443
        }
    );
    assert_eq!(tls.loopback(), None);
    assert_eq!(tls.origin().as_str(), "https://100.64.0.7:8443/");
    assert_eq!(
        parse("https://[fd7a:115c::1]").unwrap().origin().as_str(),
        "https://[fd7a:115c::1]/"
    );
    // TLS to this machine (a local terminating proxy) is still TLS.
    assert!(matches!(parse("https://127.0.0.1:8443"), Ok(ServerAddress::Tls { .. })));
    for value in ["ftp://example.com", "ws://127.0.0.1:8080", "file:///tmp/x"] {
        assert!(parse(value).is_err(), "{value}");
    }
}

#[test]
fn addresses_are_origins_without_credentials() {
    for value in [
        "http://secret@localhost",
        "https://user:secret@example.com",
        "http://localhost/path",
        "https://example.com/mcp",
        "http://localhost/?token=secret",
        "https://example.com/#fragment",
    ] {
        assert_eq!(parse(value), Err(AddressError::NotAnOrigin), "{value}");
    }
    for value in ["", "127.0.0.1:8080", "not a url", "https://"] {
        assert!(parse(value).is_err(), "{value:?}");
    }
}

#[test]
fn flag_then_environment_then_file_then_local_default() {
    let default = "http://127.0.0.1:8080";
    let (flag, environment, file) = ("https://flag.example", "https://env.example", "https://file.example");
    let host = |address: ServerAddress| match address {
        ServerAddress::Tls {
            host: Host::Name(name), ..
        } => name,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        host(select(Some(flag), Some(environment), Some(file), default).unwrap()),
        "flag.example"
    );
    assert_eq!(
        host(select(None, Some(environment), Some(file), default).unwrap()),
        "env.example"
    );
    assert_eq!(host(select(None, None, Some(file), default).unwrap()), "file.example");
    // A configuration file ends with a newline; blank values count as unset.
    assert_eq!(
        host(select(Some(""), Some(" "), Some("https://file.example\n"), default).unwrap()),
        "file.example"
    );
    // Nothing configured: exactly today's client origin and MCP endpoint.
    let local = select(None, None, None, default).unwrap();
    assert_eq!(local, loopback("127.0.0.1:8080"));
    assert_eq!(
        local.origin().join("mcp").unwrap().as_str(),
        "http://127.0.0.1:8080/mcp"
    );
    assert_eq!(local.to_string(), default);
    // An invalid higher-precedence value is an error, never skipped.
    assert_eq!(
        select(Some("http://desktop.example"), None, Some(file), default),
        Err(AddressError::PlainHttpOffLoopback)
    );
    assert_eq!(
        select(None, Some("https://x@env.example"), Some(file), default),
        Err(AddressError::NotAnOrigin)
    );
}

fn secret_cookie() -> HeaderValue {
    let mut cookie = HeaderValue::from_static("control_operator=fixture-secret");
    cookie.set_sensitive(true);
    cookie
}

/// Reads one request head; empty when the peer sent nothing.
fn request_head(stream: &mut std::net::TcpStream) -> String {
    use std::io::BufRead;
    let mut reader = std::io::BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            return head;
        }
        head.push_str(&line);
    }
}

#[test]
fn the_credential_never_follows_a_redirect_to_another_origin() {
    use std::{io::Write, net::TcpListener};
    let elsewhere = TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let target = format!("http://{}/mcp", elsewhere.local_addr().unwrap());
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = ServerAddress::Loopback(server.local_addr().unwrap());
    let answer = std::thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let head = request_head(&mut stream);
        write!(
            stream,
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        head
    });
    let client = operator_client(&address, secret_cookie(), None).unwrap();
    let response = client
        .post(address.origin().join("mcp").unwrap())
        .body("{}")
        .send()
        .unwrap();
    assert_eq!(
        response.status().as_u16(),
        307,
        "the redirect is returned, not followed"
    );
    assert!(answer.join().unwrap().contains("control_operator=fixture-secret"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        elsewhere.accept().map_err(|e| e.kind()).err(),
        Some(io::ErrorKind::WouldBlock),
        "nothing reached the redirect target"
    );
}

#[test]
fn an_https_address_never_sends_the_credential_over_plain_http() {
    use std::net::TcpListener;
    let plain = TcpListener::bind("127.0.0.1:0").unwrap();
    plain.set_nonblocking(true).unwrap();
    let address = parse("https://127.0.0.1:8443").unwrap();
    let client = operator_client(&address, secret_cookie(), None).unwrap();
    let url = format!("http://{}/mcp", plain.local_addr().unwrap());
    assert!(client.post(url).body("{}").send().is_err());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        plain.accept().map_err(|e| e.kind()).err(),
        Some(io::ErrorKind::WouldBlock)
    );
}

#[test]
fn tls_certificates_are_verified() {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::{io::Read, net::TcpListener, sync::Arc};
    // A self-signed certificate valid for 127.0.0.1 and trusted by no root.
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(
                include_bytes!("tests/self-signed-cert.der").to_vec(),
            )],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                include_bytes!("tests/self-signed-key.der").to_vec(),
            )),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address: ServerAddress = format!("https://{}", listener.local_addr().unwrap()).parse().unwrap();
    let server = std::thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut connection = rustls::ServerConnection::new(Arc::new(config)).unwrap();
        let mut plaintext = Vec::new();
        let read = rustls::Stream::new(&mut connection, &mut tcp).read_to_end(&mut plaintext);
        (read.is_ok(), plaintext)
    });
    let client = operator_client(&address, secret_cookie(), None).unwrap();
    let refused = client.post(address.origin().join("mcp").unwrap()).body("{}").send();
    assert!(refused.is_err(), "an untrusted certificate must fail the request");
    let (completed, plaintext) = server.join().unwrap();
    assert!(!completed, "the handshake must fail on the client's certificate check");
    assert!(plaintext.is_empty(), "no request, and so no credential, was sent");
}

#[test]
fn refused_requests_say_why_without_echoing_html() {
    assert!(rejection(401, "<!doctype html>…").contains("CONTROL_STATE_DIR"));
    assert!(rejection(413, "").contains("too large"));
    assert_eq!(
        rejection(400, "Unsupported MCP protocol version.\n"),
        "Control rejected the request (HTTP 400): Unsupported MCP protocol version."
    );
    assert_eq!(
        rejection(500, "<html>boom</html>"),
        "Control rejected the request (HTTP 500)."
    );
    assert_eq!(
        rejection(400, &"x".repeat(500)).len(),
        "Control rejected the request (HTTP 400): ".len() + 200
    );
}

#[test]
fn private_lan_http_requires_opt_in_and_never_allows_public_ips() {
    // Plain HTTP to LAN is refused without opt-in.
    assert!("http://192.168.1.50:8080".parse::<ServerAddress>().is_err());
    assert!("http://mac-studio.local:8080".parse::<ServerAddress>().is_err());
    assert!("http://100.80.1.2:8080".parse::<ServerAddress>().is_err());

    // With opt-in, RFC1918, Tailscale CGNAT, and .local mDNS parse as Lan.
    for ok in [
        "http://192.168.1.50:8080",
        "http://10.0.0.12:8080",
        "http://172.16.4.9:8080",
        "http://100.80.1.2:8080",
        "http://mac-studio.local:8080",
    ] {
        let parsed = ServerAddress::parse_with_lan(ok, true).expect(ok);
        assert!(matches!(parsed, ServerAddress::Lan { .. }), "{ok} -> {parsed:?}");
    }

    // Even with opt-in, public IPs and public domains MUST still require HTTPS.
    for public in [
        "http://8.8.8.8:8080",
        "http://1.1.1.1:8080",
        "http://example.com:8080",
        "http://evil.local.example.com:8080",
    ] {
        assert_eq!(
            ServerAddress::parse_with_lan(public, true),
            Err(AddressError::PlainHttpOffLoopback),
            "public host {public} must never allow plain HTTP"
        );
    }
}
