//! Copies that report as they should, and copies and strangers that do not.

use braid::join::send;
use braid::patch::PAGE;
use braid::{Gate, Layout, Patch, Region, Report, Rule, Waiting};
use std::io::Write;
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};

mod random;
use random::Random;

const LONG: Duration = Duration::from_secs(20);

fn patch(copy: u32, seed: u64) -> Patch {
    let size = 64 * PAGE;
    let mut layout = Layout::default();
    assert!(layout.add(Region { at: 0, len: size as u64, grain: 1, rule: Rule::One }));
    let (base, mut mine, mut random) = (vec![0; size], vec![0; size], Random(seed));
    for _ in 0..random.below(4_000) {
        mine[random.below(size)] = 1;
    }
    Patch::new(copy, &layout, &base, &mine, &(0..64).collect::<Vec<_>>())
}

struct Home {
    waiting: Waiting,
    at: (&'static str, u16),
    token: [u8; 16],
}

fn home(copies: u32) -> Home {
    let gate = Gate::open("127.0.0.1:0").unwrap();
    let (at, token) = (("127.0.0.1", gate.port().unwrap()), gate.token());
    Home { waiting: gate.receive(copies, Patch::most(64 * PAGE)).unwrap(), at, token }
}

fn head(token: [u8; 16], copy: u32, kind: u8, len: u64) -> Vec<u8> {
    [b"BRJ2".as_slice(), &token, &copy.to_le_bytes(), &[kind], &len.to_le_bytes(), &0u32.to_le_bytes()].concat()
}

#[test]
fn every_report_arrives_whole() {
    for round in 0..20 {
        let home = home(33);
        let copies: Vec<_> = (1..33)
            .map(|copy| {
                let report = Report::Done(patch(copy, round * 100 + u64::from(copy)));
                let (at, token) = (home.at, home.token);
                (report.clone(), thread::spawn(move || send(at, token, copy, 0, &report, LONG)))
            })
            .collect();
        assert_eq!(home.waiting.wait(LONG), []);
        let got = home.waiting.finish();
        for ((sent, copy), got) in copies.into_iter().zip(got) {
            copy.join().unwrap().expect("the copy heard that its report is there");
            assert_eq!(got, Some(sent));
        }
    }
}

#[test]
fn strangers_and_broken_reports_change_nothing() {
    let home = home(3);
    let whole = patch(1, 5).encode();
    let len = whole.len() as u64;
    let mut wrong = home.token;
    wrong[15] ^= 1;
    let tries = [
        b"GET / HTTP/1.1\r\n\r\n".to_vec(),
        [head(wrong, 1, 0, len), whole.clone()].concat(),
        // Copy 0 is the parent, and there is no copy 3.
        [head(home.token, 0, 0, len), whole.clone()].concat(),
        [head(home.token, 3, 0, len), whole.clone()].concat(),
        // The patch says it is from copy 1.
        [head(home.token, 2, 0, len), whole.clone()].concat(),
        // It dies while it sends.
        [head(home.token, 1, 0, len), whole[..whole.len() / 2].to_vec()].concat(),
        head(home.token, 1, 0, u64::MAX),
        [head(home.token, 1, 0, 4), b"junk".to_vec()].concat(),
        [head(home.token, 1, 9, 1), b"?".to_vec()].concat(),
        Vec::new(),
    ];
    for bytes in tries {
        // The gate may hang up before all of it is sent.
        let _ = TcpStream::connect(home.at).unwrap().write_all(&bytes);
    }
    assert_eq!(home.waiting.wait(Duration::from_millis(300)), [1, 2]);
    // And the gate still works.
    for copy in [2, 1] {
        send(home.at, home.token, copy, 0, &Report::Done(patch(copy, 5)), LONG).unwrap();
    }
    assert_eq!(home.waiting.wait(LONG), []);
    assert_eq!(home.waiting.finish(), [1, 2].map(|copy| Some(Report::Done(patch(copy, 5)))));
}

#[test]
fn a_copy_that_hangs_holds_up_no_other() {
    let home = home(3);
    let mut hangs = TcpStream::connect(home.at).unwrap();
    hangs.write_all(&head(home.token, 1, 0, 1_000)).unwrap();
    let start = Instant::now();
    send(home.at, home.token, 2, 0, &Report::Done(patch(2, 9)), LONG).unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(home.waiting.wait(Duration::from_millis(50)), [1]);
}

#[test]
fn the_first_report_stands_when_a_copy_sends_again() {
    let home = home(2);
    for seed in [1, 2] {
        send(home.at, home.token, 1, 0, &Report::Done(patch(1, seed)), LONG).unwrap();
    }
    assert_eq!(home.waiting.finish(), [Some(Report::Done(patch(1, 1)))]);
}

#[test]
fn a_failure_ends_the_wait_and_keeps_its_message() {
    let home = home(4);
    let (at, token) = (home.at, home.token);
    let start = Instant::now();
    let copy = thread::spawn(move || {
        // Longer than what is kept, and cut in the middle of a letter.
        send(at, token, 2, 0, &Report::Failed(format!("x{}", "é".repeat(40_000))), LONG)
    });
    assert_eq!(home.waiting.wait(LONG), [], "copies 1 and 3 are not waited for");
    assert!(start.elapsed() < Duration::from_secs(5));
    copy.join().unwrap().unwrap();
    match &home.waiting.finish()[1] {
        Some(Report::Failed(message)) => {
            assert!(message.starts_with("xéé") && message.ends_with('é') && message.len() > 65_000);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_copy_gives_up_when_nobody_is_there() {
    let gate = Gate::open("127.0.0.1:0").unwrap();
    let at = ("127.0.0.1", gate.port().unwrap());
    let token = gate.token();
    drop(gate);
    let start = Instant::now();
    assert!(send(at, token, 1, 0, &Report::Failed(String::new()), Duration::from_millis(300)).is_err());
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_copy_gives_up_soon_when_nobody_listens_any_more() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let start = std::time::Instant::now();
    let sent = send(closed, [7; 16], 1, 0, &Report::Failed(String::new()), Duration::from_secs(60));
    assert_eq!(sent.unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
    let took = start.elapsed();
    assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(10), "it took {took:?}");
}

#[test]
fn of_a_copy_made_again_only_the_latest_life_counts() {
    let home = home(3);
    let say = |copy, life, seed| send(home.at, home.token, copy, life, &Report::Done(patch(copy, seed)), LONG);
    assert_eq!(home.waiting.again(1), Some(1));
    assert_eq!(home.waiting.again(1), Some(2));
    for life in [0, 1, 3] {
        // It is told so, and does not try again until `LONG` is over.
        let start = Instant::now();
        assert_eq!(say(1, life, 7).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    let failed = Report::Failed("from long ago".into());
    assert!(send(home.at, home.token, 1, 1, &failed, LONG).is_err());
    assert!(!home.waiting.failed());
    assert_eq!(home.waiting.wait(Duration::from_millis(50)), [1, 2]);
    say(2, 0, 5).unwrap();
    assert_eq!(home.waiting.again(2), None, "it has reported, so it is not lost");
    say(1, 2, 8).unwrap();
    assert_eq!((home.waiting.again(0), home.waiting.again(3)), (None, None));
    assert_eq!(home.waiting.wait(LONG), []);
    let got = home.waiting.finish();
    assert_eq!(got, [Some(Report::Done(patch(1, 8))), Some(Report::Done(patch(2, 5)))]);
}

#[test]
fn a_copy_that_reports_while_it_is_given_up_is_taken_once_or_not_at_all() {
    let mut taken = 0;
    for round in 0..200 {
        let home = home(2);
        let (at, token) = (home.at, home.token);
        let first = thread::spawn(move || send(at, token, 1, 0, &Report::Done(patch(1, 1)), LONG));
        thread::sleep(Duration::from_micros(round * 40));
        let again = home.waiting.again(1);
        let heard = first.join().unwrap();
        // The copy, the parent and the reports agree on which of the two it was.
        assert_eq!(heard.is_ok(), again.is_none(), "{heard:?} {again:?}");
        let got = home.waiting.finish();
        assert_eq!(got[0].is_some(), again.is_none());
        taken += u32::from(again.is_none());
    }
    assert!((10..190).contains(&taken), "only one of the two was tried: taken in {taken} of 200 rounds");
}
