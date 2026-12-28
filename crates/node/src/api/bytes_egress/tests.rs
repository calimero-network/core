//! Tests of how a log row names its caller, what an export entry carries, and when a stream goes on.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use tokio::sync::Semaphore;
use tokio::time::sleep;

use super::*;

const LEASE: Duration = Duration::from_millis(50);
const STEP: Duration = Duration::from_millis(40); // a steady reader's gap, under the lease

#[test]
fn an_export_of_any_number_of_files_fits_one_entry_and_counts_them_all() {
    let refs: Vec<String> = (0..100_000).map(|n| format!("{n:064x}")).collect();
    let args = exported_args(refs.clone(), &"a".repeat(64), u64::MAX, true);
    let encoded = serde_json::to_vec(&args).unwrap().len();
    assert!(encoded < calimero_log::MAX_ENTRY_BYTES, "{encoded} bytes");
    assert_eq!(args["refs"], json!(refs[..MAX_EGRESS_ROW_REFS]));
    assert_eq!(args["refCount"], 100_000);
    assert_eq!(args["whole"], true);
}

#[test]
fn a_row_names_anonymous_callers_as_a_visitor_key_or_public() {
    let visitor = Caller::Visitor {
        link: "l".to_owned(),
        key: "ab".to_owned(),
    };
    assert_eq!(named(&visitor), "visitor:ab");
    assert_eq!(named(&Caller::Public), "public");
}

/// A switch asked as a node asks it: what it says is read at once, its answer goes when let.
struct Switch {
    says: Arc<Mutex<Option<bool>>>, // none: the check fails
    answers: Arc<Semaphore>,
    asks: Arc<AtomicU32>,
}

impl Switch {
    fn new(says: Option<bool>) -> Self {
        Self {
            says: Arc::new(Mutex::new(says)),
            answers: Arc::new(Semaphore::new(1)),
            asks: Arc::default(),
        }
    }

    fn says(&self, says: Option<bool>) {
        *self.says.lock().unwrap() = says;
    }

    fn hold_answers(&self) {
        assert_eq!(self.answers.forget_permits(1), 1);
    }

    fn let_answers_go(&self) {
        self.answers.add_permits(1);
    }

    fn asks(&self) -> u32 {
        self.asks.load(Ordering::Relaxed)
    }

    async fn judges(&self, answers: &mut Answers) -> Result<(), &'static str> {
        let ask = || {
            let (says, going) = (Arc::clone(&self.says), Arc::clone(&self.answers));
            let asks = Arc::clone(&self.asks);
            async move {
                let _n = asks.fetch_add(1, Ordering::Relaxed);
                let said = *says.lock().unwrap();
                let _go = going.acquire().await.unwrap();
                said.ok_or_else(|| ApiError::unavailable("no answer"))
            }
        };
        answers.keep(LEASE, EGRESS_GRACE, ask).await
    }

    /// Judges a chunk every `gap` until one is refused: when and why.
    async fn read_on(&self, answers: &mut Answers, gap: Duration) -> (Instant, &'static str) {
        loop {
            sleep(gap).await;
            if let Err(why) = self.judges(answers).await {
                return (Instant::now(), why);
            }
        }
    }

    /// Reads steadily until a check is under way.
    async fn read_until_asked(&self, answers: &mut Answers) {
        let before = self.asks();
        while self.asks() == before {
            sleep(STEP).await;
            self.judges(answers).await.unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_resumed_stream_asks_anew_and_is_cut_by_a_no() {
    let (switch, mut answers) = (Switch::new(Some(true)), Answers::since(Instant::now()));
    switch.hold_answers();
    switch.read_until_asked(&mut answers).await;
    switch.says(Some(false));
    switch.let_answers_go();
    sleep(Duration::from_millis(800)).await;
    assert_eq!(switch.judges(&mut answers).await, Err(TURNED_OFF));
}

#[tokio::test(start_paused = true)]
async fn a_resumed_stream_waits_for_its_answer() {
    let (switch, mut answers) = (Switch::new(Some(true)), Answers::since(Instant::now()));
    switch.hold_answers();
    sleep(LEASE).await;
    let mut judged = std::pin::pin!(switch.judges(&mut answers));
    let early = tokio::time::timeout(Duration::from_secs(1), &mut judged).await;
    assert!(early.is_err(), "did not wait: {early:?}");
    switch.let_answers_go();
    assert_eq!(judged.await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_stream_is_cut_a_grace_after_its_last_yes_was_asked_for() {
    let (switch, mut answers) = (Switch::new(Some(true)), Answers::since(Instant::now()));
    switch.hold_answers();
    switch.read_until_asked(&mut answers).await;
    let asked = answers.asked;
    while asked.elapsed() < Duration::from_secs(4) {
        sleep(STEP).await;
        switch.judges(&mut answers).await.unwrap();
    }
    switch.says(None);
    switch.let_answers_go();
    let (cut, why) = switch.read_on(&mut answers, STEP).await;
    assert_eq!(why, UNCONFIRMED);
    let after = cut - asked;
    assert!(
        (EGRESS_GRACE..EGRESS_GRACE + STEP).contains(&after),
        "{after:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_resumed_stream_without_an_answer_is_cut_after_a_grace() {
    let (switch, began) = (Switch::new(None), Instant::now());
    let mut answers = Answers::since(began);
    sleep(Duration::from_secs(1)).await;
    assert_eq!(switch.judges(&mut answers).await, Err(UNCONFIRMED));
    assert_eq!(began.elapsed().as_secs(), 1 + EGRESS_GRACE.as_secs());
    assert!(
        switch.asks() > 10,
        "asked again as it waits: {}",
        switch.asks()
    );
}

#[tokio::test(start_paused = true)]
async fn a_stream_paused_past_the_grace_goes_on_while_the_switch_is_on() {
    let (switch, mut answers) = (Switch::new(None), Answers::since(Instant::now()));
    sleep(EGRESS_GRACE * 5).await;
    let resumed = Instant::now();
    let recovers = async {
        sleep(Duration::from_secs(1)).await;
        switch.says(Some(true));
    };
    let (judged, ()) = tokio::join!(switch.judges(&mut answers), recovers);
    assert_eq!(judged, Ok(()));
    assert!(resumed.elapsed() < Duration::from_secs(2));
    sleep(STEP).await;
    assert_eq!(
        switch.judges(&mut answers).await,
        Ok(()),
        "a yes for one chunk"
    );
    switch.says(None);
    sleep(EGRESS_GRACE * 5).await;
    let resumed = Instant::now();
    assert_eq!(switch.judges(&mut answers).await, Err(UNCONFIRMED));
    assert_eq!(resumed.elapsed().as_secs(), EGRESS_GRACE.as_secs());
}

#[tokio::test(start_paused = true)]
async fn a_steady_reader_never_waits_for_an_answer_and_is_cut_by_a_no() {
    let (switch, mut answers) = (Switch::new(Some(true)), Answers::since(Instant::now()));
    switch.hold_answers();
    switch.read_until_asked(&mut answers).await;
    let before = Instant::now();
    switch.judges(&mut answers).await.unwrap();
    assert_eq!(before.elapsed(), Duration::ZERO, "waited for the answer");
    switch.let_answers_go();
    sleep(STEP).await;
    switch.judges(&mut answers).await.unwrap();
    switch.says(Some(false));
    let off = Instant::now();
    let (cut, why) = switch.read_on(&mut answers, STEP).await;
    assert_eq!(why, TURNED_OFF);
    assert!(cut - off <= EGRESS_RECHECK + STEP * 2, "{:?}", cut - off);
}

#[tokio::test(start_paused = true)]
async fn a_trickling_reader_is_cut_at_its_next_chunk() {
    let (switch, mut answers) = (Switch::new(Some(true)), Answers::since(Instant::now()));
    for _ in 0..22 {
        // not a time a steady reader's stream asks at
        sleep(LEASE).await;
        switch.judges(&mut answers).await.unwrap();
    }
    switch.says(Some(false));
    let off = Instant::now();
    let (cut, why) = switch.read_on(&mut answers, LEASE).await;
    assert_eq!((why, cut - off), (TURNED_OFF, LEASE));
}

/// Judges with a switch that is on and whose every answer takes `takes`.
async fn judged_on(answers: &mut Answers, takes: Duration) -> Result<(), &'static str> {
    let ask = || async move {
        sleep(takes).await;
        Ok(true)
    };
    answers.keep(LEASE, EGRESS_GRACE, ask).await
}

#[tokio::test(start_paused = true)]
async fn a_stream_paused_for_just_under_the_grace_goes_on_while_the_switch_is_on() {
    let takes = Duration::from_millis(100);
    let mut cut = Vec::new();
    for pause in [1000, 4850, 4950, 4999, 5000, 9000].map(Duration::from_millis) {
        let mut answers = Answers::since(Instant::now());
        sleep(pause).await;
        if judged_on(&mut answers, takes).await.is_err() {
            cut.push(pause);
        }
    }
    assert!(cut.is_empty(), "cut with the switch on after {cut:?}");
}

#[tokio::test(start_paused = true)]
async fn a_stream_whose_start_and_first_ask_are_slow_goes_on_while_the_switch_is_on() {
    let takes = Duration::from_secs(3);
    let mut answers = Answers::since(Instant::now());
    sleep(takes).await;
    assert_eq!(judged_on(&mut answers, takes).await, Ok(()));
}
