use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    thread::{self, JoinHandle},
    time::Duration,
};

use serde_json::Value;

pub(crate) fn serve_chat(
    path: &'static str,
    expected_authorization: Option<&'static str>,
    status: &'static str,
    body: impl Into<String>,
) -> (u16, JoinHandle<Value>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = body.into();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        respond(&mut socket, path, expected_authorization, status, &body)
    });
    (port, server)
}

pub(crate) fn serve_tool_turn<const N: usize>(
    path: &'static str,
    replies: [Value; N],
) -> (u16, JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        replies
            .into_iter()
            .map(|reply| {
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(
                                std::time::Instant::now() < deadline,
                                "missing provider request"
                            );
                            thread::park_timeout(Duration::from_millis(2));
                        }
                        Err(error) => panic!("provider accept: {error}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                respond(&mut socket, path, None, "200 OK", &reply.to_string())
            })
            .collect()
    });
    (port, server)
}

pub(crate) fn respond(
    socket: &mut TcpStream,
    path: &str,
    expected_authorization: Option<&str>,
    status: &str,
    body: &str,
) -> Value {
    let request = read_request(socket, path, expected_authorization);
    let content_type = if body.starts_with("data:") {
        "text/event-stream"
    } else {
        "application/json"
    };
    write!(
        socket,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    request
}

pub(crate) fn read_request(
    socket: &mut TcpStream,
    path: &str,
    expected_authorization: Option<&str>,
) -> Value {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), format!("POST {path} HTTP/1.1"));

    let mut content_length = None;
    let mut authorization = None;
    loop {
        line.clear();
        assert_ne!(
            reader.read_line(&mut line).unwrap(),
            0,
            "incomplete headers"
        );
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(value.trim().parse().unwrap());
        }
        if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.trim().to_owned());
        }
    }
    assert_eq!(authorization.as_deref(), expected_authorization);
    let mut request = vec![0; content_length.expect("missing content length")];
    reader.read_exact(&mut request).unwrap();

    serde_json::from_slice(&request).unwrap()
}
