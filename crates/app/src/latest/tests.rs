use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::*;

/// What `latest` answers within a few seconds, `None` when it stops waiting first.
fn answer<J: Send + 'static, O: Send + 'static>(latest: &mut Latest<J, O>) -> Option<O> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Some(out) = latest.take() {
            return Some(out);
        }
        if !latest.waiting() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("no answer in 5 s");
}

/// Asks made while the kept thread works on one are not all done: the newest is, the one before
/// it is dropped unstarted, and only the newest is answered. The thread stays for the next ask.
#[test]
fn only_the_newest_ask_is_answered() {
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let started = Arc::new(Mutex::new(Vec::new()));
    let seen = started.clone();
    let mut latest = Latest::new("test", Threads::Kept, move |n: u32, still: &dyn Fn() -> bool| {
        seen.lock().unwrap().push(n);
        if n == 1 {
            let _ = wait.lock().unwrap().recv();
        }
        still().then_some(n * 10)
    });
    assert!(latest.ask(1));
    while started.lock().unwrap().is_empty() {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(latest.ask(2) && latest.ask(3));
    go.send(()).unwrap();
    assert_eq!(answer(&mut latest), Some(30));
    assert!(!latest.waiting());
    assert_eq!(*started.lock().unwrap(), [1, 3]);
    assert!(latest.ask(4));
    assert_eq!(answer(&mut latest), Some(40), "the thread stays for the next ask");
}

/// With a thread for each ask, the newest is answered while one asked before it, which cannot
/// stop, still runs: it does not wait behind it, and that one's answer is not taken.
#[test]
fn a_thread_for_each_ask_does_not_wait_behind_the_one_before() {
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let mut latest = Latest::new("test", Threads::EachAsk, move |n: u32, _: &dyn Fn() -> bool| {
        if n == 1 {
            let _ = wait.lock().unwrap().recv();
        }
        Some(n * 10)
    });
    assert!(latest.ask(1));
    assert!(latest.ask(2));
    assert_eq!(answer(&mut latest), Some(20), "while the first still runs");
    go.send(()).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(latest.take(), None, "the first one's answer is not taken");
    assert!(!latest.waiting());
}

/// A job no longer waited for once it started is told so, and its answer is not taken.
#[test]
fn a_forgotten_job_is_told_and_not_answered() {
    for threads in [Threads::Kept, Threads::EachAsk] {
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (told, heard) = mpsc::channel::<bool>();
        let told = Mutex::new(told);
        let mut latest = Latest::new("test", threads, move |(): (), still: &dyn Fn() -> bool| {
            let _ = told.lock().unwrap().send(still());
            let _ = wait.lock().unwrap().recv();
            let _ = told.lock().unwrap().send(still());
            Some(())
        });
        assert!(latest.ask(()));
        let probe = latest.probe().expect("waiting");
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(true), "{threads:?}: wanted when it starts");
        latest.forget();
        assert!(!probe(), "{threads:?}");
        go.send(()).unwrap();
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)), Ok(false), "{threads:?}");
        assert_eq!(answer(&mut latest), None, "{threads:?}");
    }
}

/// A job that ends without an answer, or whose work panicked, ends the wait: nothing is waited
/// for, and the next ask is done, by the same kept thread, which lives on.
#[test]
fn a_job_without_an_answer_ends_the_wait() {
    for threads in [Threads::Kept, Threads::EachAsk] {
        let ran_on = Arc::new(Mutex::new(Vec::new()));
        let seen = ran_on.clone();
        let mut latest = Latest::new("test", threads, move |n: u32, _: &dyn Fn() -> bool| {
            seen.lock().unwrap().push(std::thread::current().id());
            match n {
                0 => panic!("the work failed"),
                1 => None,
                n => Some(n),
            }
        });
        for n in [0, 1] {
            assert!(latest.ask(n));
            assert_eq!(answer(&mut latest), None, "{threads:?}, {n}");
            assert!(!latest.waiting(), "{threads:?}, {n}");
        }
        assert!(latest.ask(7));
        assert_eq!(answer(&mut latest), Some(7), "{threads:?}");
        if threads == Threads::Kept {
            let ran_on = ran_on.lock().unwrap();
            assert!(ran_on.iter().all(|t| *t == ran_on[0]), "one thread for all three: {ran_on:?}");
        }
    }
}

/// A job that panics on the kept thread while a newer one waits behind it does not lose that
/// one: the thread lives on and answers it, so the window does not wait for ever.
#[test]
fn a_panic_does_not_lose_the_ask_after_it() {
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let (started, start) = mpsc::channel::<()>();
    let started = Mutex::new(started);
    let mut latest = Latest::new("test", Threads::Kept, move |n: u32, _: &dyn Fn() -> bool| {
        if n == 0 {
            let _ = started.lock().unwrap().send(());
            let _ = wait.lock().unwrap().recv();
            panic!("the work failed");
        }
        Some(n * 10)
    });
    assert!(latest.ask(0));
    start.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(latest.ask(2));
    go.send(()).unwrap();
    assert_eq!(answer(&mut latest), Some(20));
}

/// An answer given while it was still wanted is dropped by [`Latest::forget`], or by a newer
/// ask, not held until the next answer is taken: a chart's picture or a sorted view can be
/// large.
#[test]
fn forgetting_drops_an_answer_already_given() {
    for newer_ask in [false, true] {
        let made = Arc::new(());
        let kept = made.clone();
        let mut latest = Latest::new("test", Threads::EachAsk, move |n: u32, _: &dyn Fn() -> bool| (n == 0).then(|| kept.clone()));
        assert!(latest.ask(0));
        let start = Instant::now();
        while lock(&latest.answer).is_none() {
            assert!(start.elapsed() < Duration::from_secs(5), "no answer in 5 s");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(Arc::strong_count(&made), 3, "this test's copy, the work's and the answer's");
        if newer_ask {
            assert!(latest.ask(1));
        } else {
            latest.forget();
        }
        assert_eq!(Arc::strong_count(&made), 2, "newer ask {newer_ask}: the answer is dropped");
        assert_eq!(answer(&mut latest), None);
    }
}

/// An answer that is ready once it is no longer wanted is dropped on its thread: the window
/// does not have to look for it to let it go.
#[test]
fn an_answer_no_longer_wanted_is_dropped_on_its_thread() {
    let made = Arc::new(());
    let kept = made.clone();
    let (go, wait) = mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let (told, heard) = mpsc::channel::<()>();
    let told = Mutex::new(told);
    let mut latest = Latest::new("test", Threads::Kept, move |(): (), _: &dyn Fn() -> bool| {
        let _ = told.lock().unwrap().send(());
        let _ = wait.lock().unwrap().recv();
        let answer = kept.clone();
        let _ = told.lock().unwrap().send(());
        Some(answer)
    });
    assert!(latest.ask(()));
    heard.recv_timeout(Duration::from_secs(5)).expect("the job starts");
    latest.forget();
    go.send(()).unwrap();
    heard.recv_timeout(Duration::from_secs(5)).expect("the answer is made");
    let start = Instant::now();
    while Arc::strong_count(&made) > 2 {
        assert!(start.elapsed() < Duration::from_secs(5), "the answer is still held");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(lock(&latest.answer).is_none());
}

/// Dropping the [`Latest`] tells the job under way it is no longer wanted.
#[test]
fn dropping_it_gives_the_job_up() {
    let mut latest = Latest::new("test", Threads::EachAsk, |(): (), _: &dyn Fn() -> bool| Some(()));
    assert!(latest.ask(()));
    let probe = latest.probe().expect("waiting");
    drop(latest);
    assert!(!probe());
}
