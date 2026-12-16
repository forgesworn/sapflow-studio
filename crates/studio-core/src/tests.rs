use super::*;
const SAMPLE: &[u8] = include_bytes!("../../../fixtures/riverside.json");

#[test]
fn collection_is_a_plan_without_device_settings() {
    let show = Show::parse(SAMPLE).unwrap();
    assert_eq!((show.programme, show.preview), (0, 1));
    let stack = &show.scenes[1].layers;
    assert_eq!(stack[0].kind, Kind::Missing);
    assert_eq!(stack[1].kind, Kind::Other);
    assert!(!stack[2].visible);
    assert_eq!(stack[3].name, "Wide camera");
    assert_eq!(stack[3].kind, Kind::Camera);
    let bytes = show.save().unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("NOT_FOR_EXPORT"));
    assert_eq!(show, Show::parse(&bytes).unwrap());
}

#[test]
fn no_implicit_take() {
    let mut show = Show::demo();
    show.select(4);
    show.select(999);
    assert_eq!((show.programme, show.preview), (0, 4));
    show.take();
    assert_eq!((show.programme, show.preview), (4, 0));
    assert!(show.add("Interval").is_err());
    show.add("Guest").unwrap();
    assert_eq!((show.programme, show.preview), (4, 5));
}

#[test]
fn failures_are_bounded_and_do_not_echo_input() {
    for bytes in [
        b"private".as_slice(),
        br#"{"sources":[]}"#,
        br#"{"sources":[{"id":"scene","name":"A"},{"id":"scene","name":"A"}]}"#,
        br#"{"settings":{"key":"private"}}"#,
    ] {
        assert!(!Show::parse(bytes).unwrap_err().contains("private"));
    }
    assert!(Show::parse(&vec![0; MAX_BYTES + 1]).is_err());
    let mut show = Show::demo();
    show.programme = 77;
    assert!(Show::parse(&serde_json::to_vec(&show).unwrap()).is_err());
}

#[test]
fn record_clock_is_optional_and_independent() {
    let mut log = Log::default();
    log.mark(0, "Soundcheck", "Stage", None).unwrap();
    log.mark(2000, "Opener", "Stage", Some(540)).unwrap();
    let v: Value = serde_json::from_slice(&log.export()).unwrap();
    assert!(v[0]["recording_ms"].is_null());
    assert_eq!(v[1]["recording_ms"], 540);
    assert_eq!(clock(90061200), "25:01:01");
}

#[test]
fn ids_win_over_names_and_the_stack_is_top_first() {
    let show = Show::parse(
        br#"{"sources":[
        {"name":"Scene","id":"scene","settings":{"items":[
            {"name":"Same","source_uuid":"gone"},{"name":"Old","source_uuid":"new"}
        ]}},
        {"name":"Same","id":"image_source","uuid":"new"}
    ]}"#,
    )
    .unwrap();
    let layers = &show.scenes[0].layers;
    assert_eq!(layers[0].kind, Kind::Image);
    assert_eq!(layers[1].kind, Kind::Missing);
    assert_eq!(show.programme, 0);
}

#[test]
fn cue_notes_use_the_running_clock_across_recording_restarts() {
    let mut log = Log::default();
    log.mark(0, "Intro", "Stage", Some(23000)).unwrap();
    log.mark(89000, "First act", "Stage", Some(1000)).unwrap();
    assert_eq!(log.notes(), "00:00:00  Intro\n00:01:29  First act");
}
