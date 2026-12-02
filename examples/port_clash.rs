//! Sample flaky test, flaky for one known reason: it binds a fixed local port.
//!
//! Alone it always passes. When another copy of the same test is already
//! running, the port is taken and the bind fails.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

const PORT: u16 = 47319;

fn main() {
    let listener = TcpListener::bind(("127.0.0.1", PORT))
        .unwrap_or_else(|e| panic!("could not bind 127.0.0.1:{PORT}: {e}"));
    let server = thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4];
        conn.read_exact(&mut buf).expect("read");
        conn.write_all(&buf).expect("write");
        // Hold the port a little longer, like a test server that is torn down
        // at the end of the test.
        thread::sleep(Duration::from_millis(400));
    });
    let mut client = TcpStream::connect(("127.0.0.1", PORT)).expect("connect");
    client.write_all(b"ping").expect("send");
    let mut echo = [0u8; 4];
    client.read_exact(&mut echo).expect("receive");
    assert_eq!(&echo, b"ping");
    server.join().expect("server thread");
    println!("ok");
}
