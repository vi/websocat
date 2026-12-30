#![cfg(feature = "ioful_tests")]
use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use assert_cmd::cargo::cargo_bin;

/// Gives the listener in background some time to start.
/// Set e.g. `WEBSOCAT_TEST_SLEEP=2` (seconds) on a slow machine; keep it below `--global-timeout-ms`.
#[cfg(unix)]
const WAIT_LISTEN: &str = "sleep ${WEBSOCAT_TEST_SLEEP:-0.5}";

#[test]

fn trivial() {
    let mut cmd = cargo_bin_cmd!("websocat");
    let assert = cmd.arg("literal:12345").assert();
    assert.code(0).stdout("12345");
}

#[test]
fn logs_go_to_stderr() {
    let mut cmd = cargo_bin_cmd!("websocat");
    let assert = cmd
        .env_remove("RUST_LOG")
        .args(["-t", "lines:stdio:", "mirror:"])
        .write_stdin("abc")
        .timeout(std::time::Duration::from_secs(10))
        .assert()
        .code(0)
        .stdout("abc\n");
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(stderr.contains("WARN"), "{stderr}");
    assert!(
        stderr.contains("Sending possibly incomplete line."),
        "{stderr}"
    );
}

/// Run Websocat with given arguments, check its exit code and stdout, return its stderr
fn run_for_stderr(
    rust_log: Option<&str>,
    args: &[&str],
    code: i32,
    stdout: &'static str,
) -> String {
    let mut cmd = cargo_bin_cmd!("websocat");
    cmd.env_remove("RUST_LOG");
    if let Some(x) = rust_log {
        cmd.env("RUST_LOG", x);
    }
    let assert = cmd
        .args(args)
        .write_stdin("abc")
        .timeout(std::time::Duration::from_secs(10))
        .assert()
        .code(code)
        .stdout(stdout);
    String::from_utf8_lossy(&assert.get_output().stderr).into_owned()
}

#[test]
fn quiet_hides_logs() {
    for q in ["-q", "--quiet"] {
        let args = [q, "-t", "lines:stdio:", "mirror:"];
        assert_eq!(run_for_stderr(None, &args, 0, "abc\n"), "");
        assert_eq!(run_for_stderr(Some("trace"), &args, 0, "abc\n"), "");
    }
}

#[test]
fn quiet_compose() {
    // the option is in the last block, but the warning is from planning of the first one
    let first = [
        "--compose",
        "-b",
        "--tls-domain=x",
        "literal:A",
        "stdio:",
        ";",
    ];
    let args = [&first[..], &["-b", "literal:B", "stdio:"]].concat();
    let stderr = run_for_stderr(None, &args, 0, "AB");
    assert!(
        stderr.contains("--tls-domain option did not affect anything"),
        "{stderr}"
    );

    let args = [&first[..], &["-q", "-b", "literal:B", "stdio:"]].concat();
    assert_eq!(run_for_stderr(None, &args, 0, "AB"), "");
}

#[test]
fn quiet_keeps_startup_errors() {
    let stderr = run_for_stderr(None, &["-q", "nosuchthing:"], 1, "");
    assert!(stderr.contains("Unknown specifier"), "{stderr}");
}

#[test]
fn quiet_keeps_exit_code() {
    // Port 1 is not expected to be listened by anything
    let args = ["-b", "tcp:127.0.0.1:1", "stdio:"];
    let stderr = run_for_stderr(None, &args, 14, "");
    assert!(stderr.contains("ERROR"), "{stderr}");
    let args = [&["-q"], &args[..]].concat();
    assert_eq!(run_for_stderr(None, &args, 14, ""), "");
}

#[test]
fn debug_option() {
    let args = ["-b", "--tee=devnull:", "literal:A", "stdio:"];
    assert_eq!(run_for_stderr(None, &args, 0, "A"), "");

    let args = [&["--debug"], &args[..]].concat();
    for rust_log in [None, Some("off"), Some("trace")] {
        let stderr = run_for_stderr(rust_log, &args, 0, "A");
        // from planning
        assert!(stderr.contains("Auto-inserting tee: overlay"), "{stderr}");
        // from execution
        assert!(stderr.contains("scenario_executor"), "{stderr}");
        assert!(!stderr.contains("TRACE"), "{stderr}");
    }
}

#[test]
fn debug_compose() {
    // the option is in the last block, but the message is from planning of the first one
    let stderr = run_for_stderr(
        None,
        &[
            "--compose",
            "-b",
            "--tee=devnull:",
            "literal:A",
            "stdio:",
            ";",
            "--debug",
            "-b",
            "literal:B",
            "stdio:",
        ],
        0,
        "AB",
    );
    assert!(stderr.contains("Auto-inserting tee: overlay"), "{stderr}");
}

#[test]
fn quiet_and_debug_conflict() {
    for args in [
        &["-q", "--debug", "literal:A"][..],
        &["--compose", "-q", "literal:A", "&", "--debug", "literal:B"][..],
    ] {
        let stderr = run_for_stderr(None, args, 1, "");
        assert!(
            stderr.contains("--quiet and --debug are incompatible"),
            "{stderr}"
        );
    }
}

#[cfg(feature = "online_tests")]
#[test]
fn simple_roundtrip() {
    let mut cmd = cargo_bin_cmd!("websocat");
    let assert = cmd
        .arg("-t")
        .arg("ws://ws.vi-server.org/mirror")
        .write_stdin("12345\nqwerty\n")
        .assert();
    assert.code(0).stdout("12345\nqwerty\n");
}

#[cfg(feature = "online_tests")]
#[test]
fn binary_roundtrip() {

    let mut cmd = cargo_bin_cmd!("websocat");
    let assert = cmd
        .arg("-b")
        .arg("ws://ws.vi-server.org/mirror")
        .write_stdin("12345\nqwerty\n")
        .assert();
    assert.code(0).stdout("12345\nqwerty\n");
}

#[cfg(unix)]
#[test]
fn cmd_endpoint() {
    let mut cmd = cargo_bin_cmd!("websocat");
    let assert = cmd
        .arg("-b")
        .arg("cmd:/usr/bin/printf 'ABC\\000DEF'")
        .assert();
    assert.code(0).stdout(b"ABC\x00DEF" as &[u8]);
}

#[cfg(unix)]
#[test]
fn exec_endpoint() {
    let mut cmd = cargo_bin_cmd!("websocat");
    let assert = cmd
        .arg("-b")
        .arg("exec:/usr/bin/printf")
        .arg("--exec-args")
        .arg("%s\\000%s")
        .arg("ABC")
        .arg("DEF")
        .assert();
    assert.code(0).stdout(b"ABC\x00DEF" as &[u8]);
}

#[cfg(unix)]
#[test]
fn tricky() {
    let wsc = cargo_bin!("websocat").to_str().unwrap();
    let cmdline = format!(
        r#"
        {wsc} -b --global-timeout-ms=10000 --oneshot tcp-l:127.0.0.1:13000 mock_stream_socket:'W qqq\n|R www\n|W eee\n|R tt\n' & 
        {WAIT_LISTEN};
        {wsc} -b tcp:127.0.0.1:13000 mock_stream_socket:'R qqq\n|W www\n|R eee\n|W tt\n'
    "#
    );
    let mut cmd = Command::new("sh");
    let assert = cmd.arg("-c").arg(cmdline).assert();
    assert.code(0).stdout("").stderr("");
}

#[cfg(unix)]
#[test]
fn async_fd() {
    let wsc = cargo_bin!("websocat").to_str().unwrap();
    let cmdline = format!(
        r#"
        {wsc} -b --global-timeout-ms=10000 --oneshot tcp-l:127.0.0.1:13001 mock_stream_socket:'W qqq\n|R www\n|W eee\n|R tt\n' & 
        {WAIT_LISTEN};
        {wsc} -b tcp:127.0.0.1:13001 --exec-dup2=3 exec:{wsc} --exec-args -b async-fd:3 mock_stream_socket:'R qqq\n|W www\n|R eee\n|W tt\n'
    "#
    );
    let mut cmd = Command::new("sh");
    let assert = cmd.arg("-c").arg(cmdline).assert();
    assert.code(0).stdout("").stderr("");
}

#[cfg(unix)]
#[test]
fn async_fd_exec() {
    let wsc = cargo_bin!("websocat").to_str().unwrap();
    let cmdline = format!(
        r#"
        {wsc} -b --global-timeout-ms=10000 --oneshot tcp-l:127.0.0.1:13002 mock_stream_socket:'W qqq\n|R www\n|W eee\n|R tt\n' & 
        {WAIT_LISTEN};
        {wsc} -b tcp:127.0.0.1:13002 --exec-dup2=0,1 exec:{wsc} --exec-dup2-execve --exec-args -b async-fd:0 mock_stream_socket:'R qqq\n|W www\n|R eee\n|W tt\n'
    "#
    );
    let mut cmd = Command::new("sh");
    let assert = cmd.arg("-c").arg(cmdline).assert();
    assert.code(0).stdout("").stderr("");
}
