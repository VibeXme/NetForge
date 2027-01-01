//! Copies of this test and of curl stand in for programs, as rules go by path.

use std::net::UdpSocket;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub const FAR: &str = "1.1.1.1";

pub fn copy(dir: &Path, name: &str, of: &Path) -> String {
    let to = dir.join(name);
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::copy(of, &to).unwrap();
    to.to_str().unwrap().to_owned()
}

/// The address from which this copy of curl got an answer from the internet over TCP, if it got any.
pub fn tcp(curl: &str) -> Option<String> {
    let out = Command::new(curl).args(["-sk", "-4", "--max-time", "4", "-o", "NUL", "-w", "%{local_ip}", "https://1.1.1.1/"]).output().unwrap();
    out.status.success().then(|| String::from_utf8(out.stdout).unwrap())
}

/// Lets a copy of this test act as a program. `what` is "udp", or the path of a program to start.
pub fn act(program: &str, what: &str) -> Option<String> {
    let out = Command::new(program).args(["acts_as_a_program", "--exact", "--ignored", "--nocapture"]).env("NETFORGE_ACT", what).output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let at = out.find("result:")?;
    Some(out[at + 7..].split(';').next().unwrap().to_owned()).filter(|r| !r.is_empty())
}

pub fn acting() {
    let Ok(what) = std::env::var("NETFORGE_ACT") else { return };
    if what != "udp" {
        // Long enough for the service to notice both.
        let mut child = Command::new(what).args(["acts_as_a_program", "--exact", "--ignored", "--nocapture"]).env("NETFORGE_ACT", "udp").spawn().unwrap();
        child.wait().unwrap();
        return;
    }
    // A question about "example.com" to a name server. The answer proves that the way there and back works.
    let question = b"\x4e\x46\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01";
    let answers = |s: &UdpSocket, send: &dyn Fn(&UdpSocket) -> std::io::Result<usize>| {
        s.set_read_timeout(Some(Duration::from_millis(1500))).unwrap();
        (0..2).any(|_| send(s).is_ok() && s.recv(&mut [0; 1500]).is_ok())
    };
    // Games mostly use sockets that aren't tied to one address.
    let free = UdpSocket::bind("0.0.0.0:0").unwrap();
    let first = answers(&free, &|s| s.send_to(question, (FAR, 53)));
    let tied = UdpSocket::bind("0.0.0.0:0").unwrap();
    let second = tied.connect((FAR, 53)).is_ok() && answers(&tied, &|s| s.send(question));
    std::thread::sleep(Duration::from_millis(1500));
    let from = tied.local_addr().unwrap().ip().to_string();
    println!("result:{};", if first && second { from } else { String::new() });
}
