//! Read the JSON events the live groups sidecar writes under `--json`
//! (docs/adr/0005).
//!
//! The contract is `docs/listener_events.jsonl`: the tests below parse it, and
//! the Python tests check the sidecar against it. A line that is not an event
//! this build knows is `None` rather than an error: uv writes its own progress,
//! a traceback is not JSON, and a newer sidecar may add a kind. Every field is
//! defaulted for the same reason, so a field added or dropped does not lose the
//! line. A value not yet computed arrives as `null`.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The version `events.py` writes. Changing what a field means bumps it.
pub const PROTOCOL_VERSION: u32 = 1;

/// One factor's deviation features. `None` while nothing is scored for it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Feature {
    #[serde(default)]
    pub std: Option<f64>,
    #[serde(default)]
    pub abs_bias: Option<f64>,
}

/// A point on the group map: the first two principal components of the
/// standardized deviation features, as `live_groups.py` projects them.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MapPoint {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

/// One reference pilot on the group map.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MapPilot {
    #[serde(default)]
    pub pilot_id: String,
    #[serde(default)]
    pub group: i64,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
}

/// What `status_payload` in `live_groups.py` reports.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub given: u32,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub settling: Vec<String>,
    #[serde(default)]
    pub settling_all: bool,
    #[serde(default)]
    pub scored_seconds: f64,
    #[serde(default)]
    pub min_scored: f64,
    #[serde(default)]
    pub provisional: bool,
    #[serde(default)]
    pub group: Option<i64>,
    #[serde(default)]
    pub features: BTreeMap<String, Feature>,
    /// Where the pilot is on the group map, once there is anything to place.
    #[serde(default)]
    pub position: Option<MapPoint>,
}

/// A Callout the sidecar read as a Proposed Instruction, waiting for the
/// Instructor to confirm or dismiss it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Proposal {
    /// The Callout as typed.
    #[serde(default)]
    pub callout: String,
    /// When the Callout was spoken (RFC 3339), as the relay sent it.
    #[serde(default)]
    pub at: String,
    /// The Targets the Callout names, by factor.
    #[serde(default)]
    pub targets: BTreeMap<String, f64>,
    /// Whether every Target it names equals the Brief's next Instruction.
    #[serde(default)]
    pub matches: bool,
    /// The text the Instruction would have.
    #[serde(default)]
    pub text: String,
    /// False for a mismatch before the Flight's first Instruction.
    #[serde(default)]
    pub can_confirm: bool,
    /// The Brief's next Instruction. `None` once the Brief is used up.
    #[serde(default)]
    pub next: Option<String>,
}

/// One event from the sidecar.
#[derive(Debug, Clone, PartialEq)]
pub enum ListenerEvent {
    Fitting {
        k: u32,
        cohort_pilots: u32,
    },
    Cohort {
        agreement: f64,
        description: String,
        /// The reference pilots on the group map.
        pilots: Vec<MapPilot>,
    },
    Started {
        port: u16,
        pilot_id: String,
        flight_id: String,
        csv: String,
        instructions_csv: String,
        total: u32,
        next: Option<String>,
    },
    Resumed {
        given: u32,
        total: u32,
        text: String,
        next: Option<String>,
        /// Whole seconds left in each factor's settle window.
        settling: BTreeMap<String, u32>,
        /// The Targets now in force, by factor.
        targets: BTreeMap<String, f64>,
    },
    Instruction {
        given: u32,
        total: u32,
        text: String,
        next: Option<String>,
        settling: BTreeMap<String, u32>,
        targets: BTreeMap<String, f64>,
        /// The Callout it was given from. `None` for Give instruction.
        callout: Option<String>,
        /// Given from a Callout that did not match the Brief.
        off_brief: bool,
    },
    /// A Callout read as a Proposed Instruction.
    Proposed(Proposal),
    /// A Callout that names no Target, so proposes nothing.
    NotUnderstood {
        callout: String,
    },
    Relay {
        /// `connected`, `failed` or `disconnected`.
        state: String,
        address: String,
        message: String,
    },
    Status(Status),
    Exhausted,
    Stopped {
        scored_seconds: f64,
        given: u32,
    },
    Error {
        message: String,
    },
    /// Not from the sidecar: the reader of its stdout saw an event whose `v`
    /// is not [`PROTOCOL_VERSION`]. Sent once, ahead of that event.
    UnexpectedVersion {
        version: u32,
    },
}

#[derive(Deserialize)]
struct Fitting {
    #[serde(default)]
    k: u32,
    #[serde(default)]
    cohort_pilots: u32,
}

#[derive(Deserialize)]
struct Cohort {
    #[serde(default)]
    agreement: f64,
    #[serde(default)]
    description: String,
    #[serde(default)]
    pilots: Vec<MapPilot>,
}

#[derive(Deserialize)]
struct Started {
    #[serde(default)]
    port: u16,
    #[serde(default)]
    pilot_id: String,
    #[serde(default)]
    flight_id: String,
    #[serde(default)]
    csv: String,
    #[serde(default)]
    instructions_csv: String,
    #[serde(default)]
    total: u32,
    #[serde(default)]
    next: Option<String>,
}

/// The fields `resumed` and `instruction` share.
#[derive(Deserialize)]
struct Given {
    #[serde(default)]
    given: u32,
    #[serde(default)]
    total: u32,
    #[serde(default)]
    text: String,
    #[serde(default)]
    next: Option<String>,
    #[serde(default)]
    settling: BTreeMap<String, u32>,
    #[serde(default)]
    targets: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
struct CalloutGiven {
    #[serde(default)]
    callout: Option<String>,
    #[serde(default)]
    off_brief: bool,
}

#[derive(Deserialize)]
struct NotUnderstood {
    #[serde(default)]
    callout: String,
}

#[derive(Deserialize)]
struct Relay {
    #[serde(default)]
    state: String,
    #[serde(default)]
    address: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Stopped {
    #[serde(default)]
    scored_seconds: f64,
    #[serde(default)]
    given: u32,
}

#[derive(Deserialize)]
struct ErrorEvent {
    #[serde(default)]
    message: String,
}

/// The protocol version a line declares, if it is JSON with a `v`.
pub fn protocol_version(line: &str) -> Option<u32> {
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    u32::try_from(value.get("v")?.as_u64()?).ok()
}

/// One line of sidecar output as an event, or `None` if it is not one this
/// build understands (uv chatter, a traceback, a kind from a newer sidecar).
pub fn parse_event(line: &str) -> Option<ListenerEvent> {
    let mut value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    // A field sent as null takes its default, as a missing one does. serde
    // would otherwise refuse null for a plain number and lose the whole line.
    value.as_object_mut()?.retain(|_, field| !field.is_null());
    let kind = value.get("event")?.as_str()?.to_owned();
    Some(match kind.as_str() {
        "fitting" => {
            let e: Fitting = serde_json::from_value(value).ok()?;
            ListenerEvent::Fitting {
                k: e.k,
                cohort_pilots: e.cohort_pilots,
            }
        }
        "cohort" => {
            let e: Cohort = serde_json::from_value(value).ok()?;
            ListenerEvent::Cohort {
                agreement: e.agreement,
                description: e.description,
                pilots: e.pilots,
            }
        }
        "started" => {
            let e: Started = serde_json::from_value(value).ok()?;
            ListenerEvent::Started {
                port: e.port,
                pilot_id: e.pilot_id,
                flight_id: e.flight_id,
                csv: e.csv,
                instructions_csv: e.instructions_csv,
                total: e.total,
                next: e.next,
            }
        }
        "resumed" => {
            let e: Given = serde_json::from_value(value).ok()?;
            ListenerEvent::Resumed {
                given: e.given,
                total: e.total,
                text: e.text,
                next: e.next,
                settling: e.settling,
                targets: e.targets,
            }
        }
        "instruction" => {
            let e: Given = serde_json::from_value(value.clone()).ok()?;
            let c: CalloutGiven = serde_json::from_value(value).ok()?;
            ListenerEvent::Instruction {
                given: e.given,
                total: e.total,
                text: e.text,
                next: e.next,
                settling: e.settling,
                targets: e.targets,
                callout: c.callout,
                off_brief: c.off_brief,
            }
        }
        "proposed" => ListenerEvent::Proposed(serde_json::from_value(value).ok()?),
        "not_understood" => {
            let e: NotUnderstood = serde_json::from_value(value).ok()?;
            ListenerEvent::NotUnderstood {
                callout: e.callout,
            }
        }
        "relay" => {
            let e: Relay = serde_json::from_value(value).ok()?;
            ListenerEvent::Relay {
                state: e.state,
                address: e.address,
                message: e.message,
            }
        }
        "status" => ListenerEvent::Status(serde_json::from_value(value).ok()?),
        "exhausted" => ListenerEvent::Exhausted,
        "stopped" => {
            let e: Stopped = serde_json::from_value(value).ok()?;
            ListenerEvent::Stopped {
                scored_seconds: e.scored_seconds,
                given: e.given,
            }
        }
        "error" => {
            let e: ErrorEvent = serde_json::from_value(value).ok()?;
            ListenerEvent::Error { message: e.message }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // One line of each kind, as `live_groups --json` writes them.
    const FITTING: &str = r#"{"event": "fitting", "v": 1, "k": 3, "cohort_pilots": 15, "seed": 0}"#;
    const COHORT: &str = r#"{"event": "cohort", "v": 1, "agreement": 0.79, "description": "  group 0 (6 pilots): altitude std 39.8"}"#;
    const STARTED: &str = r#"{"event": "started", "v": 1, "host": "127.0.0.1", "port": 5001, "pilot_id": "P004", "flight_id": "P004-1", "csv": "data\\live_flight_data.csv", "instructions_csv": "data\\live_flight_data_instructions.csv", "total": 4, "next": "hold 270", "unnamed_pilot": false}"#;
    const RESUMED: &str = r#"{"event": "resumed", "v": 1, "given": 2, "total": 4, "text": "climb 4000", "settling": {"altitude": 20}, "next": "turn 360"}"#;
    const INSTRUCTION: &str = r#"{"event": "instruction", "v": 1, "given": 4, "total": 4, "text": "descend 3000", "settling": {"altitude": 30}, "next": null}"#;
    const RELAY: &str =
        r#"{"event": "relay", "v": 1, "state": "connected", "address": "127.0.0.1:61234"}"#;
    const EXHAUSTED: &str = r#"{"event": "exhausted", "v": 1}"#;
    const STOPPED: &str = r#"{"event": "stopped", "v": 1, "scored_seconds": 12.0, "given": 1}"#;
    const ERROR: &str =
        r#"{"event": "error", "v": 1, "message": "Port 5001 on 127.0.0.1 is in use"}"#;

    fn status(line: &str) -> Status {
        match parse_event(line) {
            Some(ListenerEvent::Status(status)) => status,
            other => panic!("expected a status, got {other:?}"),
        }
    }

    #[test]
    fn the_protocol_version_matches_the_sidecar() {
        // inference/pilot_inference/events.py PROTOCOL_VERSION.
        assert_eq!(PROTOCOL_VERSION, 1);
        assert_eq!(protocol_version(STARTED), Some(1));
        assert_eq!(protocol_version("not json"), None);
    }

    #[test]
    fn a_fitting_event_is_read() {
        assert_eq!(
            parse_event(FITTING),
            Some(ListenerEvent::Fitting {
                k: 3,
                cohort_pilots: 15
            })
        );
    }

    #[test]
    fn a_cohort_event_keeps_the_agreement_and_the_groups() {
        match parse_event(COHORT) {
            Some(ListenerEvent::Cohort {
                agreement,
                description,
                ..
            }) => {
                assert!((agreement - 0.79).abs() < 1e-9);
                assert!(description.contains("group 0"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_started_event_says_where_to_mirror_and_what_comes_first() {
        assert_eq!(
            parse_event(STARTED),
            Some(ListenerEvent::Started {
                port: 5001,
                pilot_id: "P004".to_string(),
                flight_id: "P004-1".to_string(),
                csv: r"data\live_flight_data.csv".to_string(),
                instructions_csv: r"data\live_flight_data_instructions.csv".to_string(),
                total: 4,
                next: Some("hold 270".to_string()),
            })
        );
    }

    #[test]
    fn a_resumed_event_says_where_the_flight_carries_on() {
        match parse_event(RESUMED) {
            Some(ListenerEvent::Resumed {
                given,
                total,
                text,
                next,
                settling,
                ..
            }) => {
                assert_eq!((given, total), (2, 4));
                assert_eq!(text, "climb 4000");
                assert_eq!(next.as_deref(), Some("turn 360"));
                assert_eq!(settling.get("altitude"), Some(&20));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_last_instruction_has_nothing_next() {
        match parse_event(INSTRUCTION) {
            Some(ListenerEvent::Instruction {
                given,
                total,
                text,
                next,
                settling,
                ..
            }) => {
                assert_eq!((given, total), (4, 4));
                assert_eq!(text, "descend 3000");
                assert_eq!(next, None);
                assert_eq!(settling.len(), 1);
                assert_eq!(settling.get("altitude"), Some(&30));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_relay_connecting_is_read() {
        assert_eq!(
            parse_event(RELAY),
            Some(ListenerEvent::Relay {
                state: "connected".to_string(),
                address: "127.0.0.1:61234".to_string(),
                message: String::new(),
            })
        );
    }

    #[test]
    fn a_failed_relay_connection_carries_its_reason() {
        let line = r#"{"event": "relay", "v": 1, "state": "failed", "message": "stream did not contain valid UTF-8"}"#;
        match parse_event(line) {
            Some(ListenerEvent::Relay { state, message, .. }) => {
                assert_eq!(state, "failed");
                assert!(message.contains("UTF-8"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn running_out_of_brief_is_read() {
        assert_eq!(parse_event(EXHAUSTED), Some(ListenerEvent::Exhausted));
    }

    #[test]
    fn a_stopped_event_is_read() {
        assert_eq!(
            parse_event(STOPPED),
            Some(ListenerEvent::Stopped {
                scored_seconds: 12.0,
                given: 1
            })
        );
    }

    #[test]
    fn an_error_event_carries_its_message() {
        assert_eq!(
            parse_event(ERROR),
            Some(ListenerEvent::Error {
                message: "Port 5001 on 127.0.0.1 is in use".to_string()
            })
        );
    }

    #[test]
    fn a_waiting_status_is_read() {
        let status = status(r#"{"event":"status","v":1,"state":"waiting","given":0,"total":4}"#);
        assert_eq!(status.state, "waiting");
        assert_eq!((status.given, status.total), (0, 4));
        assert_eq!(status.group, None);
        assert!(status.settling.is_empty());
    }

    #[test]
    fn a_settling_status_names_the_factors() {
        let status = status(
            r#"{"event":"status","v":1,"state":"nothing_scored","given":1,"total":4,
                "settling":["altitude","heading"],"settling_all":false,
                "scored_seconds":0.0,"min_scored":60.0,"provisional":true,"group":null,"features":{}}"#,
        );
        assert_eq!(status.state, "nothing_scored");
        assert_eq!(status.settling, vec!["altitude", "heading"]);
        assert!(!status.settling_all);
        assert!(status.provisional);
        assert_eq!(status.group, None);
    }

    #[test]
    fn a_scoring_status_carries_the_group_and_the_features() {
        let status = status(
            r#"{"event":"status","v":1,"at":"2026-12-01T10:00:00-06:00","state":"scoring",
                "given":3,"total":4,"settling":[],"settling_all":false,
                "scored_seconds":92.5,"min_scored":60.0,"provisional":false,"group":1,
                "features":{"altitude":{"std":12.5,"abs_bias":4.5},
                            "heading":{"std":1.25,"abs_bias":0.5}}}"#,
        );
        assert_eq!(status.group, Some(1));
        assert!(!status.provisional);
        assert_eq!(status.scored_seconds, 92.5);
        assert_eq!(status.min_scored, 60.0);
        assert_eq!(
            status.features.get("altitude"),
            Some(&Feature {
                std: Some(12.5),
                abs_bias: Some(4.5)
            })
        );
        assert_eq!(status.features.len(), 2);
    }

    /// JSON has no NaN, so the sidecar sends a factor with nothing scored as null.
    #[test]
    fn a_factor_not_yet_computed_is_none_not_a_lost_line() {
        let status = status(
            r#"{"event":"status","v":1,"state":"scoring","given":1,"total":1,
                "provisional":true,"group":null,
                "features":{"altitude":{"std":3.0,"abs_bias":1.0},
                            "heading":{"std":null,"abs_bias":null}}}"#,
        );
        assert_eq!(
            status.features.get("heading"),
            Some(&Feature {
                std: None,
                abs_bias: None
            })
        );
        assert_eq!(status.features["altitude"].std, Some(3.0));
    }

    /// A sidecar that drops a field must not take the window down.
    #[test]
    fn a_status_missing_fields_still_parses() {
        let status = status(r#"{"event":"status","v":1,"state":"scoring"}"#);
        assert_eq!(status.given, 0);
        assert_eq!(status.group, None);
        assert!(status.features.is_empty());
    }

    #[test]
    fn a_field_this_build_does_not_know_is_ignored() {
        assert_eq!(
            parse_event(r#"{"event":"stopped","v":1,"scored_seconds":1.0,"given":1,"later":true}"#),
            Some(ListenerEvent::Stopped {
                scored_seconds: 1.0,
                given: 1
            })
        );
    }

    #[test]
    fn uv_chatter_and_tracebacks_are_not_events() {
        assert_eq!(parse_event("Installed 1 package in 10ms"), None);
        assert_eq!(parse_event(""), None);
        assert_eq!(parse_event("Traceback (most recent call last):"), None);
        assert_eq!(parse_event("[1, 2]"), None);
        assert_eq!(parse_event(r#"{"no_event": 1}"#), None);
    }

    #[test]
    fn a_kind_this_build_does_not_know_is_ignored_rather_than_fatal() {
        assert_eq!(parse_event(r#"{"event": "from_the_future", "v": 2}"#), None);
    }

    #[test]
    fn a_truncated_line_is_ignored() {
        assert_eq!(parse_event(r#"{"event": "status", "given""#), None);
    }

    /// One line per shape of event the sidecar writes. The Python tests fail
    /// if the sidecar writes an event matching none of them.
    const CONTRACT: &str = include_str!("../../docs/listener_events.jsonl");

    #[test]
    fn every_event_in_the_shared_contract_is_read() {
        let mut kinds = std::collections::BTreeSet::new();
        for line in CONTRACT.lines() {
            assert!(parse_event(line).is_some(), "not read: {line}");
            assert_eq!(protocol_version(line), Some(PROTOCOL_VERSION), "{line}");
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            kinds.insert(value["event"].as_str().unwrap().to_string());
        }
        // inference/pilot_inference/events.py EVENT_KINDS.
        let expected = [
            "cohort",
            "error",
            "exhausted",
            "fitting",
            "instruction",
            "not_understood",
            "proposed",
            "relay",
            "resumed",
            "started",
            "status",
            "stopped",
        ];
        assert_eq!(
            kinds.iter().map(String::as_str).collect::<Vec<_>>(),
            expected
        );
    }

    #[test]
    fn a_number_sent_as_null_takes_its_default_rather_than_losing_the_line() {
        assert_eq!(
            parse_event(r#"{"event":"stopped","v":1,"scored_seconds":null,"given":2}"#),
            Some(ListenerEvent::Stopped {
                scored_seconds: 0.0,
                given: 2
            })
        );
        let status = status(r#"{"event":"status","v":1,"state":"scoring","min_scored":null}"#);
        assert_eq!(status.min_scored, 0.0);
    }

    // --- What the Live groups panel needs (#293) ---------------------------

    #[test]
    fn a_cohort_event_carries_the_group_map() {
        let line = r#"{"event":"cohort","v":1,"agreement":0.8,"description":"",
            "pilots":[{"pilot_id":"P01","group":0,"x":-1.5,"y":0.25},
                      {"pilot_id":"P02","group":2,"x":2.0,"y":-0.5}]}"#;
        match parse_event(line) {
            Some(ListenerEvent::Cohort { pilots, .. }) => assert_eq!(
                pilots,
                vec![
                    MapPilot {
                        pilot_id: "P01".to_string(),
                        group: 0,
                        x: -1.5,
                        y: 0.25
                    },
                    MapPilot {
                        pilot_id: "P02".to_string(),
                        group: 2,
                        x: 2.0,
                        y: -0.5
                    },
                ]
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_status_carries_where_the_pilot_is_on_the_map() {
        let placed = status(r#"{"event":"status","v":1,"state":"scoring","position":{"x":0.5,"y":-1.25}}"#);
        assert_eq!(placed.position, Some(MapPoint { x: 0.5, y: -1.25 }));
        let unplaced = status(r#"{"event":"status","v":1,"state":"scoring","position":null}"#);
        assert_eq!(unplaced.position, None);
    }

    #[test]
    fn an_instruction_and_a_resume_carry_the_targets_in_force() {
        let line = r#"{"event":"instruction","v":1,"given":1,"total":4,"text":"hold",
            "targets":{"altitude":3000.0,"heading":270.0,"vertical_speed":0.0,"airspeed":100.0}}"#;
        match parse_event(line) {
            Some(ListenerEvent::Instruction { targets, .. }) => {
                assert_eq!(targets.len(), 4);
                assert_eq!(targets["heading"], 270.0);
                assert_eq!(targets["vertical_speed"], 0.0);
            }
            other => panic!("{other:?}"),
        }
        match parse_event(RESUMED) {
            // RESUMED was written before targets existed: a missing field is empty.
            Some(ListenerEvent::Resumed { targets, .. }) => assert!(targets.is_empty()),
            other => panic!("{other:?}"),
        }
    }

    // --- Callouts (#294) -------------------------------------------------------

    #[test]
    fn a_proposed_instruction_is_read() {
        let line = r#"{"event":"proposed","v":1,"callout":"turn left heading two five zero",
            "at":"2026-12-01T10:02:00.000-06:00","targets":{"heading":250.0},
            "matches":false,"text":"turn left heading two five zero","can_confirm":true,
            "next":"Turn right heading 360"}"#;
        assert_eq!(
            parse_event(line),
            Some(ListenerEvent::Proposed(Proposal {
                callout: "turn left heading two five zero".into(),
                at: "2026-12-01T10:02:00.000-06:00".into(),
                targets: [("heading".to_string(), 250.0)].into(),
                matches: false,
                text: "turn left heading two five zero".into(),
                can_confirm: true,
                next: Some("Turn right heading 360".into()),
            }))
        );
    }

    #[test]
    fn a_callout_not_understood_is_read() {
        assert_eq!(
            parse_event(r#"{"event":"not_understood","v":1,"callout":"roger"}"#),
            Some(ListenerEvent::NotUnderstood {
                callout: "roger".into()
            })
        );
    }

    #[test]
    fn an_instruction_says_whether_it_came_from_a_callout_and_was_off_brief() {
        let line = r#"{"event":"instruction","v":1,"given":3,"total":4,
            "text":"turn left heading two five zero","callout":"turn left heading two five zero",
            "off_brief":true}"#;
        match parse_event(line) {
            Some(ListenerEvent::Instruction {
                callout, off_brief, ..
            }) => {
                assert_eq!(callout.as_deref(), Some("turn left heading two five zero"));
                assert!(off_brief);
            }
            other => panic!("{other:?}"),
        }
        // Given with the button: no Callout.
        match parse_event(r#"{"event":"instruction","v":1,"given":1,"callout":null,"off_brief":false}"#) {
            Some(ListenerEvent::Instruction {
                callout, off_brief, ..
            }) => {
                assert_eq!(callout, None);
                assert!(!off_brief);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_line_ending_in_crlf_is_read() {
        assert_eq!(
            parse_event(&format!("{EXHAUSTED}\r\n")),
            Some(ListenerEvent::Exhausted)
        );
    }
}
