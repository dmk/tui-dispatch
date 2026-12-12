//! Timed runs of Crate Scout's EventBus loop using the scripted local catalog.

use std::{
    env,
    hint::black_box,
    time::{Duration, Instant},
};

use crate_scout::scenario::{Session, Step};

const NAVIGATION_SAMPLES: usize = 2_000;
const BURST_SAMPLES: usize = 9;
const REFRESHES_PER_BURST: usize = 128;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let observe = env::var_os("CRATE_SCOUT_OBSERVE").is_some();
    let idle = env::var_os("CRATE_SCOUT_IDLE").is_some();
    let mut session = Session::start(80, 20, observe).await.unwrap();
    session.step(Step::Search("tui".into())).await.unwrap();
    session
        .step(Step::Complete {
            request: 1,
            items: (0..5).map(|index| format!("tui-widget-{index}")).collect(),
            pages: 3,
            error: None,
        })
        .await
        .unwrap();
    if idle {
        let frames = session.frames();
        let start = Instant::now();
        session.idle(Duration::from_secs(3)).await.unwrap();
        assert_eq!(session.frames(), frames);
        println!("Idle for {:.3}s, 0 redraws", start.elapsed().as_secs_f64());
    } else {
        navigation(&mut session).await;
        refresh_bursts(&mut session).await;
        println!("Observed dispatches: {}", session.observed_dispatches());
    }
    session.finish().await.unwrap();
}

async fn navigation(session: &mut Session) {
    for index in 0..32 {
        session.step(arrow(index)).await.unwrap();
    }
    let frames = session.frames();
    let mut samples = Vec::with_capacity(NAVIGATION_SAMPLES);
    for index in 0..NAVIGATION_SAMPLES {
        let step = arrow(index);
        let start = Instant::now();
        session.step(step).await.unwrap();
        samples.push(start.elapsed());
    }
    assert_eq!(session.frames() - frames, NAVIGATION_SAMPLES);
    report("Navigation input through render", &mut samples);
}

fn arrow(index: usize) -> Step {
    let key = ["down", "up"][index % 2];
    Step::Press(key.into())
}

async fn refresh_bursts(session: &mut Session) {
    let refresh = Step::Press("f5".into());
    let cancel = Step::Press("esc".into());
    for _ in 0..16 {
        session.step(refresh.clone()).await.unwrap();
        session.step(cancel.clone()).await.unwrap();
    }
    let mut samples = Vec::with_capacity(BURST_SAMPLES);
    for _ in 0..BURST_SAMPLES {
        let start = Instant::now();
        for _ in 0..REFRESHES_PER_BURST {
            session.step(refresh.clone()).await.unwrap();
            session.step(cancel.clone()).await.unwrap();
        }
        samples.push(start.elapsed() / REFRESHES_PER_BURST as u32);
    }
    black_box(session.snapshot());
    report(
        "Refresh and cancel through two renders and task drop",
        &mut samples,
    );
}

fn report(label: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let quantile = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
    println!(
        "{label}: p50 {:?}, p95 {:?}, p99 {:?}",
        quantile(50),
        quantile(95),
        quantile(99)
    );
}
