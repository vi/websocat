extern crate websocat;

extern crate env_logger;
extern crate futures;
extern crate tokio;
extern crate tokio_timer;

use futures::future::Future;

use websocat::{spec, Options, WebsocatConfiguration3};

fn dflt() -> Options {
    Default::default()
}

macro_rules! wt {
    ($core:ident, $s1:expr, $s2:expr,delay = $ms:expr, $($rest:tt)*) => {{
        let s1 = spec($s1).unwrap();
        let s2 = spec($s2).unwrap();

        let delay = tokio_timer::Delay::new(std::time::Instant::now() + std::time::Duration::new(0, $ms * 1_000_000)).map_err(|_|());

        delay.and_then(|()| wt!(stage2, h2, s1, s2, $($rest)*) )
    }};
    ($core:ident, $s1:expr, $s2:expr,nodelay,$($rest:tt)*) => {{
        let s1 = spec($s1).unwrap();
        let s2 = spec($s2).unwrap();

        wt!(stage2, h2, s1, s2, $($rest)*)
    }};
    (stage2, $h2:ident, $s1:ident, $s2:ident, noopts,$($rest:tt)*) => {
        wt!(stage2, $h2, $s1, $s2, opts=Default::default(),$($rest)*)
    };
    (stage2, $h2:ident, $s1:ident, $s2:ident, opts=$opts:expr,$($rest:tt)*) => {{

        let websocat = WebsocatConfiguration3 {
            opts: $opts,
            $s1,
            $s2,
        };

        websocat.serve(
            wt!(stage3, $($rest)*),
        )
    }};
    (stage3, errpanic,) => {
        std::rc::Rc::new(|e| {
            eprintln!("{}", e);
            panic!();
        })
    };
    (stage3, errignore,) => {
        std::rc::Rc::new(|_| {

        })
    };
}

macro_rules! prepare {
    ($core:ident) => {
        let _ = env_logger::try_init();
        let mut $core = tokio::runtime::current_thread::Runtime::new().unwrap();
    };
}
macro_rules! run {
    ($core:ident, $prog:expr) => {
        $core.block_on($prog).map_err(|()| panic!()).unwrap();
    };
}

#[test]
fn trivial() {
    prepare!(core);
    let prog = wt!(
        core,
        "literal:qwerty",
        "assert:qwerty",
        nodelay,
        noopts,
        errpanic,
    );
    run!(core, prog);
}

#[test]
fn tcp() {
    prepare!(core);
    let prog1 = wt!(
        core,
        "literal:qwert2y",
        "tcp-l:127.0.0.1:45912",
        nodelay,
        noopts,
        errpanic,
    );
    let prog2 = wt!(
        core,
        "tcp:127.0.0.1:45912",
        "assert:qwert2y",
        delay = 200,
        noopts,
        errpanic,
    );

    let prog = prog1.join(prog2);
    run!(core, prog);
}

#[test]
fn ws() {
    prepare!(core);
    let prog1 = wt!(
        core,
        "literal:qwert3y",
        "ws-l:127.0.0.1:45913",
        nodelay,
        noopts,
        errpanic,
    );
    let prog2 = wt!(
        core,
        "ws://127.0.0.1:45913/ololo",
        "assert:qwert3y",
        delay = 200,
        noopts,
        errpanic,
    );

    let prog = prog1.join(prog2);
    run!(core, prog);
}

#[test]
fn ws_ll() {
    prepare!(core);
    let prog1 = wt!(
        core,
        "literal:qwert3y",
        "ws-ll-s:tcp-l:127.0.0.1:45915",
        nodelay,
        noopts,
        errpanic,
    );
    let prog2 = wt!(
        core,
        "ws-ll-c:tcp:127.0.0.1:45915",
        "assert:qwert3y",
        delay = 200,
        noopts,
        errpanic,
    );

    let prog = prog1.join(prog2);
    run!(core, prog);
}


#[test]
fn ws_persist() {
    prepare!(core);
    let prog1 = wt!(
        core,
        "ws-l:127.0.0.1:45914",
        "literal:qwert4y",
        nodelay,
        noopts,
        errignore,
    );
    let prog2 = wt!(
        core,
        "literal:invalid_connection_request",
        "tcp:127.0.0.1:45914",
        delay = 200,
        noopts,
        errpanic,
    );
    let prog3 = wt!(
        core,
        "ws://127.0.0.1:45914/ololo",
        "assert:qwert4y",
        delay = 400,
        noopts,
        errpanic,
    );

    core.spawn(prog1);
    core.spawn(prog2);
    let prog = prog3;
    run!(core, prog);
}

#[test]
#[cfg(unix)]
fn unix() {
    prepare!(core);
    let prog1 = wt!(
        core,
        "literal:qwert3y",
        "unix-l:zxc",
        nodelay,
        opts = Options {
            unlink_unix_socket: true,
            ..dflt()
        },
        errpanic,
    );
    let prog2 = wt!(
        core,
        "unix-c:zxc",
        "assert:qwert3y",
        delay = 200,
        noopts,
        errpanic,
    );

    let prog = prog1.join(prog2);
    run!(core, prog);
    let _ = ::std::fs::remove_file("zxc");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "android"))]
fn abstract_() {
    prepare!(core);
    let prog1 = wt!(
        core,
        "literal:qwert4y",
        "abstract-l:zxc",
        nodelay,
        noopts,
        errpanic,
    );
    let prog2 = wt!(
        core,
        "abstract-c:zxc",
        "assert:qwert4y",
        delay = 200,
        noopts,
        errpanic,
    );

    let prog = prog1.join(prog2);
    run!(core, prog);
}

#[cfg(unix)]
fn run_with_stdout_to_devnull(args: &[&str], input: Option<&[u8]>) -> std::process::ExitStatus {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new(env!("CARGO_BIN_EXE_websocat"))
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    for _ in 0..100 {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    panic!("websocat did not exit in time");
}

/// Redirecting stdin or stdout to /dev/null used to fail on Mac, see #89
#[test]
#[cfg(unix)]
fn stdio_devnull() {
    // websocat -b - mirror: < /dev/null > /dev/null
    assert!(run_with_stdout_to_devnull(&["-b", "-", "mirror:"], None).success());
    // echo qwerty | websocat -b - mirror: > /dev/null
    assert!(run_with_stdout_to_devnull(&["-b", "-", "mirror:"], Some(b"qwerty\n")).success());
}

#[test]
#[cfg(unix)]
fn ws_unix_server_aliases() {
    let s1 = spec("l-ws-unix:zxc").unwrap();
    assert_eq!(format!("{:?}", s1), r#"WsServer(UnixListen("zxc"))"#);
    let s2 = spec("l-ws-abstract:zxc").unwrap();
    assert_eq!(format!("{:?}", s2), r#"WsServer(AbstractListen("zxc"))"#);
}

/// Runs websocat with `ADDR` in arguments replaced by the address of a server that records the request
fn record_handshake_request(args: &[&str]) -> Vec<String> {
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let timeout = std::time::Duration::from_secs(10);
        socket.set_read_timeout(Some(timeout)).unwrap();
        std::io::BufReader::new(socket)
            .lines()
            .map(|x| x.unwrap())
            .take_while(|x| !x.is_empty())
            .collect()
    });
    // fails, as the server disconnects without replying
    let _ = Command::new(env!("CARGO_BIN_EXE_websocat"))
        .args(args.iter().map(|x| x.replace("ADDR", &addr)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    // don't wait forever if websocat has not connected
    let _ = std::net::TcpStream::connect(&addr);
    server.join().unwrap()
}

fn find_headers<'a>(request: &'a [String], name: &str) -> Vec<&'a str> {
    request[1..]
        .iter()
        .map(|x| x.split_once(": ").unwrap())
        .filter(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
        .collect()
}

#[test]
fn custom_host_header() {
    let r = record_handshake_request(&["-H=Host: Example.com:80", "-", "ws://ADDR//a/b%20c?d=e"]);
    assert_eq!(r[0], "GET //a/b%20c?d=e HTTP/1.1");
    assert_eq!(find_headers(&r, "Host"), ["Example.com:80"]);

    let r = record_handshake_request(&["-H=host:example.com", "-H=X: y", "-", "ws://ADDR?"]);
    assert_eq!(r[0], "GET /? HTTP/1.1");
    assert_eq!(find_headers(&r, "Host"), ["example.com"]);
    assert_eq!(find_headers(&r, "X"), ["y"]);
}

#[test]
fn custom_host_header_keeps_credentials_from_url() {
    let r = record_handshake_request(&["-H=Host: example.com", "-", "ws://user:pass@ADDR/"]);
    assert_eq!(find_headers(&r, "Host"), ["example.com"]);
    assert_eq!(find_headers(&r, "Authorization"), ["Basic dXNlcjpwYXNz"]);
}

#[test]
fn custom_host_header_ws_connect() {
    let r = record_handshake_request(&[
        "-H=Host: example.com",
        "--ws-c-uri=ws://example.org/a",
        "-",
        "ws-c:tcp:ADDR",
    ]);
    assert_eq!(r[0], "GET /a HTTP/1.1");
    assert_eq!(find_headers(&r, "Host"), ["example.com"]);
}

#[test]
fn default_host_header() {
    let r = record_handshake_request(&["-H=X: y", "-", "ws://ADDR/"]);
    let host = find_headers(&r, "Host");
    assert_eq!(host.len(), 1);
    assert!(host[0].starts_with("127.0.0.1:"));
}
