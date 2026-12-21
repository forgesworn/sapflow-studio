//! Open a copy produced by Studio 0.14.0, save under a new name and reopen it.
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use studio_core::{Kind, Show};

fn main() {
    let fixture = include_bytes!("studio-0.14.show.json");
    let temp = PathBuf::from(std::env::args_os().nth(1).expect("empty scratch folder"));
    let original = temp.join("old.show.json");
    File::create_new(&original)
        .unwrap()
        .write_all(fixture)
        .unwrap();
    let mut show = Show::open(&original).unwrap();
    assert_eq!(show.title, "Riverside Sessions");
    assert_eq!((show.programme, show.preview), (2, 3));
    assert_eq!(show.scenes[2].name, "Interview");
    assert_eq!(show.scenes[3].name, "Encore");
    let layers = &show.scenes[1].layers;
    assert_eq!(layers[0].kind, Kind::Missing);
    assert_eq!(layers[2].kind, Kind::Browser);
    assert!(!layers[2].visible);
    assert_eq!(layers[3].kind, Kind::Camera);
    assert_eq!(show.save().unwrap(), fixture.strip_suffix(b"\n").unwrap());
    show.take();
    let updated = temp.join("new.show.json");
    File::create_new(&updated)
        .unwrap()
        .write_all(&show.save().unwrap())
        .unwrap();
    assert_eq!(Show::open(&updated).unwrap(), show);
    assert_eq!(fs::read(original).unwrap(), fixture);
}
