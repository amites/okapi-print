//! Asks the user whether a website may use the service, and remembers the
//! answer.
//!
//! Like the reference service, a request from a website the user has not
//! decided about is held while a dialog asks them. Unlike it, a web page
//! cannot use this to wear the user down or to shut others out:
//!
//! - there is one dialog at a time and no queue: while it is open, every
//!   other unknown website is refused;
//! - after a dialog that ends in anything but "allow", no dialog is shown
//!   for a while, and the pause doubles each time that happens in a row;
//! - only a few requests wait for the answer; the rest are refused at once;
//! - the dialog's default answer is to block, so a key press meant for
//!   another window cannot allow a website;
//! - a dialog nobody answers closes by itself, and that website is not asked
//!   about again for a while.
//!
//! Both answers are saved in the data directory. The file is read when the
//! service starts; removing a line from it while the service is stopped
//! makes the service ask about that website again. A program that embeds
//! the service can list and change the answers while it runs.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::origin::{is_website, normalize};

const SAVED_FILE: &str = "websites.json";
const SAVED_FILE_PARTIAL: &str = "websites.json.partial";
/// Requests that can be waiting for the user's answer at once. Each keeps a
/// connection, and connections are limited.
const MAX_HELD: usize = 8;
/// Refusals kept. The pauses between dialogs make this many take weeks to
/// collect; past it a refusal is honoured but no longer saved.
const MAX_BLOCKED: usize = 500;
/// The pause after a refused or ignored dialog stops doubling here.
const MAX_REST_DOUBLINGS: u32 = 7;
const COULD_NOT_SAVE: &str = "could not save the answer for";
const NOT_AN_OBJECT: &str = "expected an object with \"allowed\" and \"blocked\" lists";
const NOT_A_WEBSITE: &str = "is not a website address; one looks like https://app.example.com";
const BLOCKED_LIST_FULL: &str = "the list of blocked websites is full; remove one first";

/// What the user said about a website.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Block,
}

/// Puts the question to the user. `None` means nobody answered, or there is
/// no way to ask on this system.
pub trait Prompter: Send + Sync {
    fn ask(&self, origin: &str) -> Option<Answer>;
}

/// For a machine with nobody to ask: every unknown website is refused.
pub struct NoPrompter;

impl Prompter for NoPrompter {
    fn ask(&self, _origin: &str) -> Option<Answer> {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How long a request waits for the user. Shorter than the time a
    /// connection is allowed to live, so the request gets a proper refusal.
    pub hold: Duration,
    /// How long a website whose dialog nobody answered is refused without
    /// asking again.
    pub quiet: Duration,
    /// How long no dialog at all is shown after one that was refused or
    /// ignored. Doubles for each such dialog in a row, up to 128 times this.
    pub rest: Duration,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            hold: Duration::from_secs(40),
            quiet: Duration::from_secs(5 * 60),
            rest: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    #[serde(default)]
    allowed: BTreeSet<String>,
    #[serde(default)]
    blocked: BTreeSet<String>,
}

impl Saved {
    fn answer(&self, origin: &str) -> Option<Answer> {
        if self.blocked.contains(origin) {
            Some(Answer::Block)
        } else if self.allowed.contains(origin) {
            Some(Answer::Allow)
        } else {
            None
        }
    }

    /// Records an answer; false when it is a refusal and that list is full.
    fn record(&mut self, origin: &str, answer: Answer) -> bool {
        match answer {
            Answer::Allow => {
                self.blocked.remove(origin);
                self.allowed.insert(origin.to_string());
            }
            Answer::Block => {
                if self.blocked.len() >= MAX_BLOCKED && !self.blocked.contains(origin) {
                    return false;
                }
                self.allowed.remove(origin);
                self.blocked.insert(origin.to_string());
            }
        }
        true
    }
}

fn named(path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{}: {error}", path.display()))
}

fn load(path: &Path) -> io::Result<Saved> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Saved::default()),
        Err(error) => return Err(named(path, error)),
    };
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| named(path, error))?;
    if !value.is_object() {
        return Err(named(path, NOT_AN_OBJECT));
    }
    let saved: Saved = serde_json::from_value(value).map_err(|error| named(path, error))?;
    Ok(Saved {
        allowed: saved.allowed.iter().map(|origin| normalize(origin)).collect(),
        blocked: saved.blocked.iter().map(|origin| normalize(origin)).collect(),
    })
}

/// Writes the whole file beside the old one and swaps it in, so a crash
/// part-way leaves the old answers intact.
fn save(path: &Path, text: String) -> io::Result<()> {
    let partial = path.with_file_name(SAVED_FILE_PARTIAL);
    fs::write(&partial, text + "\n").map_err(|error| named(&partial, error))?;
    fs::rename(&partial, path).map_err(|error| named(path, error))
}

/// `None` until the dialog is over; then what the user said, if anything.
type Outcome = Option<Option<Answer>>;

#[derive(Default)]
struct State {
    saved: Saved,
    /// The website whose dialog is open, and the channel its waiting
    /// requests listen on.
    asking: Option<(String, watch::Receiver<Outcome>)>,
    /// Requests waiting on that channel.
    held: usize,
    /// Websites whose dialog went unanswered, and when.
    unanswered: HashMap<String, Instant>,
    /// No dialog is shown before this moment.
    resting_until: Option<Instant>,
    /// Dialogs in a row that did not end in "allow".
    refusals_in_a_row: u32,
}

pub struct Approvals {
    path: PathBuf,
    prompter: Arc<dyn Prompter>,
    timing: Timing,
    state: Mutex<State>,
    /// Held while the file is written, so that whoever writes last writes
    /// the newest answers.
    saving: Mutex<()>,
}

/// The saved answers, each list in alphabetical order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Websites {
    pub allowed: Vec<String>,
    pub blocked: Vec<String>,
}

/// One request waiting for the answer; gives its place back when it stops
/// waiting, including when its connection goes away.
struct Held<'a>(&'a Approvals);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.state().held -= 1;
    }
}

impl Approvals {
    /// Loads the saved answers from `data_dir`. A file that cannot be read
    /// is an error, not an empty list: it may hold websites the user blocked.
    pub fn load(data_dir: &Path, prompter: Arc<dyn Prompter>, timing: Timing) -> io::Result<Arc<Approvals>> {
        let path = data_dir.join(SAVED_FILE);
        let saved = load(&path)?;
        Ok(Arc::new(Approvals {
            path,
            prompter,
            timing,
            state: Mutex::new(State {
                saved,
                ..State::default()
            }),
            saving: Mutex::new(()),
        }))
    }

    /// Writes the answers as they are now. Blocks on the disk.
    fn persist(&self) -> io::Result<()> {
        let _saving = self.saving.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let text = serde_json::to_string_pretty(&self.state().saved).map_err(io::Error::other)?;
        save(&self.path, text)
    }

    /// The answers saved so far.
    pub fn websites(&self) -> Websites {
        let state = self.state();
        Websites {
            allowed: state.saved.allowed.iter().cloned().collect(),
            blocked: state.saved.blocked.iter().cloned().collect(),
        }
    }

    /// Allows a website from now on, without asking. Blocks on the disk.
    pub fn allow(&self, origin: &str) -> io::Result<()> {
        self.decide(origin, Some(Answer::Allow))
    }

    /// Refuses a website from now on, without asking. Blocks on the disk.
    pub fn block(&self, origin: &str) -> io::Result<()> {
        self.decide(origin, Some(Answer::Block))
    }

    /// Drops the answer for a website, so it is asked about the next time
    /// it calls. Blocks on the disk.
    pub fn forget(&self, origin: &str) -> io::Result<()> {
        self.decide(origin, None)
    }

    /// The change holds from this moment even if it cannot be written, as a
    /// dialog's answer does; the error says it will not outlive this run.
    /// A dialog already open for the same website still records whatever
    /// the user answers there: that answer is the later one.
    fn decide(&self, origin: &str, answer: Option<Answer>) -> io::Result<()> {
        let origin = normalize(origin.trim().trim_end_matches('/'));
        if !is_website(&origin) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{origin} {NOT_A_WEBSITE}")));
        }
        {
            let mut state = self.state();
            match answer {
                Some(answer) => {
                    if !state.saved.record(&origin, answer) {
                        return Err(io::Error::other(BLOCKED_LIST_FULL));
                    }
                }
                None => {
                    state.saved.allowed.remove(&origin);
                    state.saved.blocked.remove(&origin);
                }
            }
            // The user has spoken about this website; an earlier dialog it
            // left unanswered no longer counts against it.
            state.unanswered.remove(&origin);
        }
        self.persist()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // Nothing done under this lock can leave the state half-changed.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether `origin` may use the service, asking the user if they have
    /// not said. `origin` must already be a well-formed website address.
    pub async fn allows(self: &Arc<Self>, origin: &str) -> bool {
        let origin = normalize(origin);
        let (mut waiting, _held) = {
            let mut state = self.state();
            if let Some(answer) = state.saved.answer(&origin) {
                return answer == Answer::Allow;
            }
            let quiet = self.timing.quiet;
            state.unanswered.retain(|_, since| since.elapsed() < quiet);
            if state.unanswered.contains_key(&origin) || state.held >= MAX_HELD {
                return false;
            }
            let waiting = match &state.asking {
                Some((asked, waiting)) if *asked == origin => waiting.clone(),
                // Another website's dialog is open: no queue.
                Some(_) => return false,
                None if state.resting_until.is_some_and(|until| Instant::now() < until) => return false,
                None => {
                    let (answered, waiting) = watch::channel(None);
                    state.asking = Some((origin.clone(), waiting.clone()));
                    tokio::spawn(self.clone().ask(origin, answered));
                    waiting
                }
            };
            state.held += 1;
            (waiting, Held(self))
        };
        let answered = tokio::time::timeout(self.timing.hold, waiting.wait_for(Option::is_some)).await;
        matches!(answered, Ok(Ok(answer)) if *answer == Some(Some(Answer::Allow)))
    }

    /// Shows the dialog for one website and records what came of it. Runs
    /// to the end even if every request that was waiting has given up, so
    /// the answer is there for the website's next request.
    async fn ask(self: Arc<Self>, origin: String, answered: watch::Sender<Outcome>) {
        let (prompter, asked) = (self.prompter.clone(), origin.clone());
        let answer = tokio::task::spawn_blocking(move || prompter.ask(&asked))
            .await
            .unwrap_or(None);
        let changed = {
            let mut state = self.state();
            if answer == Some(Answer::Allow) {
                state.refusals_in_a_row = 0;
                state.resting_until = None;
            } else {
                let doublings = state.refusals_in_a_row.min(MAX_REST_DOUBLINGS);
                state.resting_until = Some(Instant::now() + self.timing.rest * 2u32.pow(doublings));
                state.refusals_in_a_row += 1;
            }
            match answer {
                Some(answer) if state.saved.record(&origin, answer) => true,
                // Unanswered, or no room left to remember a refusal: the
                // website is not asked about again for a while.
                _ => {
                    state.unanswered.insert(origin.clone(), Instant::now());
                    false
                }
            }
        };
        // Written before the dialog's place is given up, so saves happen in
        // the order the answers were given.
        if changed {
            let this = self.clone();
            let saved = tokio::task::spawn_blocking(move || this.persist()).await;
            if let Ok(Err(error)) = saved {
                // The answer still holds until the service stops.
                eprintln!("{COULD_NOT_SAVE} {origin}: {error}");
            }
        }
        self.state().asking = None;
        let _ = answered.send(Some(answer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SITE: &str = "https://app.example.test";

    struct Fake {
        answer: Option<Answer>,
        delay: Duration,
        asked: AtomicUsize,
    }

    impl Fake {
        fn new(answer: Option<Answer>, delay: Duration) -> Arc<Fake> {
            Arc::new(Fake {
                answer,
                delay,
                asked: AtomicUsize::new(0),
            })
        }

        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }
    }

    impl Prompter for Fake {
        fn ask(&self, _origin: &str) -> Option<Answer> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.delay);
            self.answer
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("label-print-bridge-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn quick() -> Timing {
        Timing {
            hold: Duration::from_secs(5),
            quiet: Duration::from_secs(60),
            rest: Duration::ZERO,
        }
    }

    fn approvals(dir: &Path, fake: &Arc<Fake>, timing: Timing) -> Arc<Approvals> {
        Approvals::load(dir, fake.clone(), timing).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_allowed_website_is_asked_about_once_and_remembered() {
        let dir = temp_dir("approval-allow");
        let fake = Fake::new(Some(Answer::Allow), Duration::ZERO);
        let first = approvals(&dir, &fake, quick());
        assert!(first.allows(SITE).await);
        assert!(first.allows("HTTPS://APP.EXAMPLE.TEST/").await);
        assert_eq!(fake.asked(), 1);

        // A restart reads the answer back without asking.
        let nobody = Fake::new(None, Duration::ZERO);
        assert!(approvals(&dir, &nobody, quick()).allows(SITE).await);
        assert_eq!(nobody.asked(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn answers_can_be_listed_and_changed_without_a_dialog() {
        let dir = temp_dir("approval-edit");
        let nobody = Fake::new(None, Duration::ZERO);
        let first = approvals(&dir, &nobody, quick());

        first.allow(" HTTPS://App.Example.Test/ ").unwrap();
        first.block("https://other.example.test").unwrap();
        assert_eq!(
            first.websites(),
            Websites {
                allowed: vec![SITE.to_string()],
                blocked: vec!["https://other.example.test".to_string()],
            }
        );
        assert!(first.allows(SITE).await);
        assert!(!first.allows("https://other.example.test").await);

        // Changing sides moves the website; it is never on both lists.
        first.block(SITE).unwrap();
        first.allow("https://other.example.test").unwrap();
        assert!(!first.allows(SITE).await);
        assert!(first.allows("https://other.example.test").await);
        assert_eq!(first.websites().blocked, vec![SITE.to_string()]);
        assert_eq!(nobody.asked(), 0);

        // The changes are on disk, and a forgotten website is asked about again.
        let would_allow = Fake::new(Some(Answer::Allow), Duration::ZERO);
        let second = approvals(&dir, &would_allow, quick());
        assert!(!second.allows(SITE).await);
        assert_eq!(would_allow.asked(), 0);
        second.forget(SITE).unwrap();
        assert!(second.websites().blocked.is_empty());
        assert!(second.allows(SITE).await);
        assert_eq!(would_allow.asked(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_website_address_can_be_added() {
        let dir = temp_dir("approval-edit-bad");
        let nobody = Fake::new(None, Duration::ZERO);
        let approvals = approvals(&dir, &nobody, quick());
        for bad in ["", "app.example.test", "https://app.example.test/page", "ftp://app.example.test", "https://a b"] {
            assert!(approvals.allow(bad).is_err(), "{bad}");
            assert!(approvals.block(bad).is_err(), "{bad}");
        }
        assert_eq!(approvals.websites(), Websites::default());
        assert!(!dir.join(SAVED_FILE).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_given_by_hand_ends_the_quiet_after_an_ignored_dialog() {
        let dir = temp_dir("approval-edit-quiet");
        let nobody = Fake::new(None, Duration::ZERO);
        let approvals = approvals(&dir, &nobody, quick());
        assert!(!approvals.allows(SITE).await);
        approvals.allow(SITE).unwrap();
        assert!(approvals.allows(SITE).await);
        approvals.forget(SITE).unwrap();
        // Forgotten on purpose: the next call may ask again.
        assert!(!approvals.allows(SITE).await);
        assert_eq!(nobody.asked(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_change_that_cannot_be_saved_is_reported() {
        let dir = temp_dir("approval-edit-unsaved");
        let nobody = Fake::new(None, Duration::ZERO);
        let approvals = approvals(&dir, &nobody, quick());
        fs::remove_dir_all(&dir).unwrap();
        assert!(approvals.allow(SITE).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_blocked_website_is_refused_and_remembered() {
        let dir = temp_dir("approval-block");
        let fake = Fake::new(Some(Answer::Block), Duration::ZERO);
        let first = approvals(&dir, &fake, quick());
        assert!(!first.allows(SITE).await);
        assert!(!first.allows(SITE).await);
        assert_eq!(fake.asked(), 1);

        let would_allow = Fake::new(Some(Answer::Allow), Duration::ZERO);
        assert!(!approvals(&dir, &would_allow, quick()).allows(SITE).await);
        assert_eq!(would_allow.asked(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unanswered_dialog_refuses_without_saving_and_is_not_repeated_at_once() {
        let dir = temp_dir("approval-unanswered");
        let fake = Fake::new(None, Duration::ZERO);
        let approvals = approvals(&dir, &fake, quick());
        assert!(!approvals.allows(SITE).await);
        assert!(!approvals.allows(SITE).await);
        assert_eq!(fake.asked(), 1);
        assert!(!dir.join(SAVED_FILE).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unanswered_website_is_asked_about_again_after_the_quiet_time() {
        let dir = temp_dir("approval-quiet");
        let fake = Fake::new(None, Duration::ZERO);
        let timing = Timing {
            quiet: Duration::from_millis(50),
            ..quick()
        };
        let approvals = approvals(&dir, &fake, timing);
        assert!(!approvals.allows(SITE).await);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(!approvals.allows(SITE).await);
        assert_eq!(fake.asked(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn requests_arriving_together_share_one_dialog() {
        let dir = temp_dir("approval-shared");
        let fake = Fake::new(Some(Answer::Allow), Duration::from_millis(200));
        let approvals = approvals(&dir, &fake, quick());
        let requests: Vec<_> = (0..8)
            .map(|_| {
                let approvals = approvals.clone();
                tokio::spawn(async move { approvals.allows(SITE).await })
            })
            .collect();
        for request in requests {
            assert!(request.await.unwrap());
        }
        assert_eq!(fake.asked(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn while_one_dialog_is_open_other_websites_are_refused_without_one() {
        let dir = temp_dir("approval-no-queue");
        let fake = Fake::new(Some(Answer::Allow), Duration::from_millis(300));
        let approvals = approvals(&dir, &fake, quick());
        let first = {
            let approvals = approvals.clone();
            tokio::spawn(async move { approvals.allows(SITE).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = Instant::now();
        for index in 0..5 {
            assert!(!approvals.allows(&format!("https://site{index}.example.test")).await);
        }
        assert!(started.elapsed() < Duration::from_millis(150), "refusals must not wait");
        assert!(first.await.unwrap());
        assert_eq!(fake.asked(), 1);
        // Those websites were not written off: with the dialog gone, one is asked about.
        assert!(approvals.allows("https://site0.example.test").await);
        assert_eq!(fake.asked(), 2);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_few_requests_wait_for_the_answer() {
        let dir = temp_dir("approval-held");
        let fake = Fake::new(Some(Answer::Allow), Duration::from_millis(400));
        let approvals = approvals(&dir, &fake, quick());
        let requests: Vec<_> = (0..MAX_HELD + 6)
            .map(|_| {
                let approvals = approvals.clone();
                tokio::spawn(async move { approvals.allows(SITE).await })
            })
            .collect();
        let mut served = 0;
        for request in requests {
            served += usize::from(request.await.unwrap());
        }
        assert_eq!(served, MAX_HELD);
        assert_eq!(approvals.state().held, 0);
        assert_eq!(fake.asked(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_goes_away_gives_its_place_back() {
        let dir = temp_dir("approval-dropped");
        let fake = Fake::new(Some(Answer::Allow), Duration::from_millis(300));
        let approvals = approvals(&dir, &fake, quick());
        let requests: Vec<_> = (0..MAX_HELD)
            .map(|_| {
                let approvals = approvals.clone();
                tokio::spawn(async move { approvals.allows(SITE).await })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(approvals.state().held, MAX_HELD);
        for request in &requests {
            request.abort();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(approvals.state().held, 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refused_and_ignored_dialogs_are_followed_by_a_growing_pause() {
        for answer in [Some(Answer::Block), None] {
            let dir = temp_dir("approval-rest");
            let fake = Fake::new(answer, Duration::ZERO);
            let timing = Timing {
                rest: Duration::from_millis(300),
                ..quick()
            };
            let approvals = approvals(&dir, &fake, timing);
            assert!(!approvals.allows("https://one.example.test").await);
            // During the pause nobody is asked about anything.
            assert!(!approvals.allows("https://two.example.test").await);
            assert_eq!(fake.asked(), 1);
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(!approvals.allows("https://two.example.test").await);
            assert_eq!(fake.asked(), 2);
            // The second pause is twice as long.
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(!approvals.allows("https://three.example.test").await);
            assert_eq!(fake.asked(), 2);
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!approvals.allows("https://three.example.test").await);
            assert_eq!(fake.asked(), 3);
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn allowing_a_website_ends_the_pauses() {
        let dir = temp_dir("approval-rest-reset");
        let fake = Fake::new(Some(Answer::Allow), Duration::ZERO);
        let timing = Timing {
            rest: Duration::from_secs(60),
            ..quick()
        };
        let approvals = approvals(&dir, &fake, timing);
        for index in 0..3 {
            assert!(approvals.allows(&format!("https://site{index}.example.test")).await);
        }
        assert_eq!(fake.asked(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_longest_pause_is_bounded() {
        let longest = Timing::default().rest * 2u32.pow(MAX_REST_DOUBLINGS);
        assert_eq!(longest, Duration::from_secs(64 * 60));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_stops_waiting_but_a_late_answer_is_still_saved() {
        let dir = temp_dir("approval-late");
        let fake = Fake::new(Some(Answer::Allow), Duration::from_millis(400));
        let timing = Timing {
            hold: Duration::from_millis(50),
            ..quick()
        };
        let approvals = approvals(&dir, &fake, timing);
        assert!(!approvals.allows(SITE).await);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert!(approvals.allows(SITE).await);
        assert_eq!(fake.asked(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_file_stops_the_service_from_starting() {
        let dir = temp_dir("approval-damaged");
        fs::write(dir.join(SAVED_FILE), "{ not json").unwrap();
        let error = Approvals::load(&dir, Arc::new(NoPrompter), quick()).err().unwrap().to_string();
        assert!(error.contains(SAVED_FILE), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_edited_file_is_read_without_regard_to_case_and_blocking_wins() {
        let dir = temp_dir("approval-edited");
        let text = r#"{"allowed": ["HTTPS://App.Example.Test/", "https://both.example.test"],
                       "blocked": ["https://both.example.test"]}"#;
        fs::write(dir.join(SAVED_FILE), text).unwrap();
        let fake = Fake::new(None, Duration::ZERO);
        let approvals = approvals(&dir, &fake, quick());
        assert!(approvals.allows(SITE).await);
        assert!(!approvals.allows("https://both.example.test").await);
        assert_eq!(fake.asked(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_file_that_is_not_an_object_stops_the_service_from_starting() {
        let dir = temp_dir("approval-array");
        fs::write(dir.join(SAVED_FILE), r#"[["https://app.example.test"], []]"#).unwrap();
        let error = Approvals::load(&dir, Arc::new(NoPrompter), quick()).err().unwrap().to_string();
        assert!(error.contains(NOT_AN_OBJECT), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_full_block_list_takes_no_new_refusals_but_allowing_always_works() {
        let mut saved = Saved::default();
        for index in 0..MAX_BLOCKED {
            assert!(saved.record(&format!("https://site{index}.example.test"), Answer::Block));
        }
        assert!(!saved.record("https://one-more.example.test", Answer::Block));
        assert!(saved.record("https://site0.example.test", Answer::Block));
        assert!(saved.record("https://one-more.example.test", Answer::Allow));
        // An answer moves between lists.
        assert!(saved.record("https://site0.example.test", Answer::Allow));
        assert_eq!(saved.answer("https://site0.example.test"), Some(Answer::Allow));
        assert_eq!(saved.blocked.len(), MAX_BLOCKED - 1);
    }
}
