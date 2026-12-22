//! Records a local label-print service's HTTP behaviour as fixtures, and
//! replays those fixtures against any implementation of the same protocol.

pub mod cases;
pub mod fixture;
pub mod http;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use cases::{Case, TAG_HARDWARE, TAG_ORIGIN_PROMPT};
use fixture::{differences, Fixture, HardwareMatch, Scrubber};
use http::{Outcome, RawRequest, Scheme, Target};

const COMMAND_CAPTURE: &str = "capture";
const COMMAND_CHECK: &str = "check";
const FLAG_HTTP: &str = "--http";
const FLAG_HTTPS: &str = "--https";
const FLAG_FIXTURES: &str = "--fixtures";
const FLAG_RAW: &str = "--raw";
const FLAG_ORIGIN_PROMPT: &str = "--include-origin-prompt";
const FLAG_EXACT_HARDWARE: &str = "--exact-hardware";
const FLAG_NO_HARDWARE: &str = "--no-hardware";

const DEFAULT_HTTP_URL: &str = "http://127.0.0.1:9100";
const DEFAULT_HTTPS_URL: &str = "https://127.0.0.1:9101";
const DEFAULT_FIXTURES_DIR: &str = "fixtures/reference";
/// Unscrubbed captures. The `local_` prefix keeps them out of version control.
const DEFAULT_RAW_DIR: &str = "local_captures/reference";
const FIXTURE_EXTENSION: &str = "json";

const DEFAULT_DEVICE_PATH: &str = "/default?type=printer";
/// Upper bound on unrecorded reads used to empty a printer's output buffer.
const MAX_DRAIN_READS: usize = 40;
/// The buffer counts as empty after this many empty reads in a row.
const DRAIN_EMPTY_READS_NEEDED: usize = 6;
const DRAIN_PAUSE: Duration = Duration::from_millis(500);
/// How often a case that waits for a printer's answer is repeated.
const MAX_BODY_RETRIES: usize = 20;
const BODY_RETRY_PAUSE: Duration = Duration::from_millis(300);
const DEVICE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

const USAGE: &str = "\
Usage:
  conformance capture [--http URL] [--https URL] [--fixtures DIR] [--raw DIR] [--include-origin-prompt]
  conformance check   [--http URL] [--https URL] [--fixtures DIR] [--include-origin-prompt]
                      [--exact-hardware | --no-hardware]

capture  Sends every case to the service and writes one fixture per case.
         Scrubbed fixtures go to --fixtures, untouched ones to --raw.
check    Replays the cases against a service and compares with the fixtures.

--exact-hardware compares printer-dependent responses by value instead of by
shape. Use it with the same printer the fixtures were recorded from.

--no-hardware leaves out every case whose answer depends on a printer, for
targets that cannot talk to one yet.

--include-origin-prompt also runs the case that makes the service ask the
user to approve an unknown website. Someone has to dismiss that dialog.";

pub struct Options {
    pub command: String,
    pub http: Target,
    pub https: Target,
    pub fixtures: PathBuf,
    pub raw: PathBuf,
    pub include_origin_prompt: bool,
    pub hardware_match: HardwareMatch,
    /// Leave out every case tagged as hardware.
    pub skip_hardware: bool,
}

impl Options {
    /// Options for replaying `fixtures` against a target, for use from tests.
    pub fn for_check(http: Target, https: Target, fixtures: PathBuf) -> Options {
        Options {
            command: COMMAND_CHECK.to_string(),
            http,
            https,
            fixtures,
            raw: PathBuf::from(DEFAULT_RAW_DIR),
            include_origin_prompt: false,
            hardware_match: HardwareMatch::Shape,
            skip_hardware: false,
        }
    }
}

pub fn parse_options(arguments: &[String]) -> Result<Options, String> {
    let command = arguments.first().ok_or("missing command")?.clone();
    if command != COMMAND_CAPTURE && command != COMMAND_CHECK {
        return Err(format!("unknown command {command}"));
    }
    let mut options = Options {
        command,
        http: Target::parse(DEFAULT_HTTP_URL)?,
        https: Target::parse(DEFAULT_HTTPS_URL)?,
        fixtures: PathBuf::from(DEFAULT_FIXTURES_DIR),
        raw: PathBuf::from(DEFAULT_RAW_DIR),
        include_origin_prompt: false,
        hardware_match: HardwareMatch::Shape,
        skip_hardware: false,
    };
    let mut rest = arguments[1..].iter();
    while let Some(flag) = rest.next() {
        let mut value = || {
            rest.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            FLAG_HTTP => options.http = Target::parse(&value()?)?,
            FLAG_HTTPS => options.https = Target::parse(&value()?)?,
            FLAG_FIXTURES => options.fixtures = PathBuf::from(value()?),
            FLAG_RAW => options.raw = PathBuf::from(value()?),
            FLAG_ORIGIN_PROMPT => options.include_origin_prompt = true,
            FLAG_EXACT_HARDWARE => options.hardware_match = HardwareMatch::Exact,
            FLAG_NO_HARDWARE => options.skip_hardware = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    if options.http.scheme != Scheme::Http || options.https.scheme != Scheme::Https {
        return Err(format!("{FLAG_HTTP} must be an http URL and {FLAG_HTTPS} an https URL"));
    }
    Ok(options)
}

/// Asks the target which printer is its default, if it has one.
fn default_device(options: &Options) -> Result<Option<Value>, String> {
    let request = RawRequest {
        method: "GET".to_string(),
        path: DEFAULT_DEVICE_PATH.to_string(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    match http::send(&options.http, &request, DEVICE_LOOKUP_TIMEOUT) {
        Ok(Outcome::Response(response)) => Ok(serde_json::from_slice::<Value>(&response.body)
            .ok()
            .filter(|device| device.get("uid").is_some())),
        Ok(Outcome::TimedOut) => Err("the service did not answer the default-device lookup".to_string()),
        Err(error) => Err(format!("cannot reach {}: {error}", options.http.authority())),
    }
}

/// Never fails: a request that cannot be completed is recorded as a
/// transport error so the rest of the suite still runs.
fn run_case(options: &Options, case: &Case) -> (Fixture, bool) {
    let target = match case.scheme {
        Scheme::Http => &options.http,
        Scheme::Https => &options.https,
    };
    if let Some(drain) = &case.drain {
        // A printer can still be sending when a read comes back empty, so
        // one empty read is not proof that its buffer is.
        let mut empty_in_a_row = 0;
        for _ in 0..MAX_DRAIN_READS {
            match http::send(target, drain, case.timeout) {
                Ok(Outcome::Response(response)) if response.body.is_empty() => empty_in_a_row += 1,
                Ok(Outcome::Response(_)) => empty_in_a_row = 0,
                _ => break,
            }
            if empty_in_a_row == DRAIN_EMPTY_READS_NEEDED {
                break;
            }
            thread::sleep(DRAIN_PAUSE);
        }
    }
    let mut outcome = http::send(target, &case.request, case.timeout);
    if case.retry_until_body {
        for attempt in 0..MAX_BODY_RETRIES {
            if !matches!(&outcome, Ok(Outcome::Response(response)) if response.body.is_empty()) {
                break;
            }
            if attempt == MAX_BODY_RETRIES / 2 {
                if let Some(nudge) = &case.nudge {
                    // The answer to this is left for the next drain to discard.
                    let _ = http::send(target, nudge, case.timeout);
                }
            }
            thread::sleep(BODY_RETRY_PAUSE);
            outcome = http::send(target, &case.request, case.timeout);
        }
    }
    thread::sleep(case.settle);
    let fixture = Fixture::record(case, &outcome);
    let unanswered = case.retry_until_body && fixture.has_empty_body();
    (fixture, unanswered)
}

/// Runs every selected case in order. Returns the unscrubbed results and the
/// ids of cases that waited for a printer's answer and never got one.
fn run_suite(options: &Options) -> Result<(Vec<Fixture>, Vec<String>), String> {
    let device = default_device(options)?;
    if device.is_none() {
        eprintln!("No default printer reported; cases that talk to a printer are left out.");
    }
    let mut recorded = Vec::new();
    let mut unanswered = Vec::new();
    for case in cases::build(device.as_ref()) {
        if case.has_tag(TAG_ORIGIN_PROMPT) && !options.include_origin_prompt {
            continue;
        }
        if case.has_tag(TAG_HARDWARE) && options.skip_hardware {
            continue;
        }
        eprintln!("  {}", case.id);
        let (fixture, no_answer) = run_case(options, &case);
        if no_answer {
            unanswered.push(fixture.id.clone());
        }
        recorded.push(fixture);
    }
    Ok((recorded, unanswered))
}

/// Returns the scrubbed fixtures and the ids of any that still contain a
/// serial number afterwards.
fn scrub_all(recorded: &[Fixture]) -> (Vec<Fixture>, Vec<String>) {
    let mut scrubber = Scrubber::default();
    for fixture in recorded {
        scrubber.learn_fixture(fixture);
    }
    let scrubbed: Vec<Fixture> = recorded.iter().map(|fixture| scrubber.scrub(fixture)).collect();
    let leaks = scrubbed
        .iter()
        .filter(|fixture| !scrubber.leaks(fixture).is_empty())
        .map(|fixture| fixture.id.clone())
        .collect();
    (scrubbed, leaks)
}

fn fixture_path(directory: &Path, id: &str) -> PathBuf {
    directory.join(format!("{id}.{FIXTURE_EXTENSION}"))
}

fn write_fixtures(directory: &Path, fixtures: &[Fixture]) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    for fixture in fixtures {
        let path = fixture_path(directory, &fixture.id);
        let mut text = serde_json::to_string_pretty(fixture).map_err(|error| error.to_string())?;
        text.push('\n');
        fs::write(&path, text).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

fn read_fixture(directory: &Path, id: &str) -> Result<Option<Fixture>, String> {
    let path = fixture_path(directory, id);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub fn capture(options: &Options) -> Result<bool, String> {
    if options.skip_hardware {
        return Err(format!("{FLAG_NO_HARDWARE} only applies to {COMMAND_CHECK}"));
    }
    eprintln!("Capturing from {}", options.http.authority());
    let (recorded, unanswered) = run_suite(options)?;
    if !unanswered.is_empty() {
        return Err(format!(
            "nothing written; the printer never answered in: {}",
            unanswered.join(", ")
        ));
    }
    // A fixture is a statement about the reference service, so a request that
    // did not complete must not become one.
    let incomplete: Vec<String> = recorded
        .iter()
        .filter(|fixture| fixture.is_transport_error())
        .map(|fixture| format!("{}: {}", fixture.id, fixture.error.as_deref().unwrap_or("no detail")))
        .collect();
    if !incomplete.is_empty() {
        return Err(format!("nothing written; requests failed:\n  {}", incomplete.join("\n  ")));
    }
    let (scrubbed, leaks) = scrub_all(&recorded);
    if !leaks.is_empty() {
        return Err(format!(
            "nothing written; serial numbers would survive scrubbing in: {}",
            leaks.join(", ")
        ));
    }
    write_fixtures(&options.raw, &recorded)?;
    write_fixtures(&options.fixtures, &scrubbed)?;
    println!(
        "Wrote {} fixtures to {} (unscrubbed copies in {})",
        recorded.len(),
        options.fixtures.display(),
        options.raw.display()
    );
    Ok(true)
}

/// Replays the suite and prints one line per case. `Ok(true)` means every
/// replayed case matched its fixture.
pub fn check(options: &Options) -> Result<bool, String> {
    eprintln!("Checking {}", options.http.authority());
    let (actual, _) = scrub_all(&run_suite(options)?.0);
    let (mut passed, mut failed, mut unrecorded) = (0, 0, 0);
    for got in &actual {
        let Some(want) = read_fixture(&options.fixtures, &got.id)? else {
            println!("NO FIXTURE  {}", got.id);
            unrecorded += 1;
            continue;
        };
        // The service answers on this computer only, so it runs on the same
        // system as the suite.
        let want = want.on_platform(std::env::consts::OS);
        let found = differences(&want, got, options.hardware_match);
        if found.is_empty() {
            println!("PASS        {}", got.id);
            passed += 1;
        } else {
            println!("FAIL        {}", got.id);
            for difference in &found {
                println!("              {difference}");
            }
            failed += 1;
        }
    }

    // A fixture nobody replayed is a gap, not a pass. Printer cases are
    // expected to be missing when no printer is attached.
    let replayed: Vec<&str> = actual.iter().map(|fixture| fixture.id.as_str()).collect();
    // Every case the suite has, including those this run could not select.
    let placeholder_device = Value::Object(Default::default());
    let known: Vec<&str> = cases::build(Some(&placeholder_device))
        .iter()
        .map(|case| case.id)
        .collect();
    let (mut skipped, mut orphaned) = (0, 0);
    for entry in fs::read_dir(&options.fixtures)
        .map_err(|error| format!("{}: {error}", options.fixtures.display()))?
    {
        let path = entry.map_err(|error| error.to_string())?.path();
        let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.extension().and_then(|e| e.to_str()) != Some(FIXTURE_EXTENSION) || replayed.contains(&id) {
            continue;
        }
        let fixture = read_fixture(&options.fixtures, id)?.filter(|_| known.contains(&id));
        let reason = match fixture {
            Some(fixture) if fixture.tags.iter().any(|tag| tag == TAG_ORIGIN_PROMPT) => {
                "needs --include-origin-prompt"
            }
            Some(fixture) if fixture.tags.iter().any(|tag| tag == TAG_HARDWARE) => {
                if options.skip_hardware {
                    "left out by --no-hardware"
                } else {
                    "the target reported no default printer"
                }
            }
            _ => {
                // Nothing replays this fixture any more, so it proves nothing.
                println!("ORPHANED    {id} (no case replays this fixture)");
                orphaned += 1;
                continue;
            }
        };
        println!("SKIPPED     {id} ({reason})");
        skipped += 1;
    }

    println!(
        "{passed} passed, {failed} failed, {skipped} skipped, {unrecorded} without a fixture, {orphaned} orphaned"
    );
    Ok(passed > 0 && failed == 0 && unrecorded == 0 && orphaned == 0)
}

/// Runs the command line and returns the process exit code.
pub fn run_cli(arguments: &[String]) -> ExitCode {
    let options = match parse_options(arguments) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let result = if options.command == COMMAND_CAPTURE {
        capture(&options)
    } else {
        check(&options)
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn defaults_point_at_the_local_service() {
        let options = parse_options(&arguments(&[COMMAND_CHECK])).unwrap();
        assert_eq!(options.http.authority(), "127.0.0.1:9100");
        assert_eq!(options.https.authority(), "127.0.0.1:9101");
        assert!(!options.include_origin_prompt);
    }

    #[test]
    fn rejects_bad_invocations() {
        assert!(parse_options(&arguments(&[])).is_err());
        assert!(parse_options(&arguments(&["print"])).is_err());
        assert!(parse_options(&arguments(&[COMMAND_CHECK, FLAG_HTTP])).is_err());
        assert!(parse_options(&arguments(&[COMMAND_CHECK, "--nope"])).is_err());
        assert!(parse_options(&arguments(&[COMMAND_CHECK, FLAG_HTTP, "https://127.0.0.1:9101"])).is_err());
    }

    #[test]
    fn accepts_overrides() {
        let options = parse_options(&arguments(&[
            COMMAND_CAPTURE,
            FLAG_HTTP,
            "http://127.0.0.1:19100",
            FLAG_FIXTURES,
            "out",
            FLAG_ORIGIN_PROMPT,
        ]))
        .unwrap();
        assert_eq!(options.http.port, 19100);
        assert_eq!(options.fixtures, PathBuf::from("out"));
        assert!(options.include_origin_prompt);
    }
}
