//! Local OBS companion. Commands run off the UI thread. No profile, input,
//! service, recording or streaming settings are requested or changed.
use base64::{Engine, engine::general_purpose::STANDARD};
use image::RgbaImage;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::Cursor,
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use studio_core::{Kind, Layer, Show};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};

type Result<T> = std::result::Result<T, &'static str>;
const TIMEOUT: Duration = Duration::from_secs(3);
const BAD: &str = "Unexpected reply. Check that OBS WebSocket v5 is enabled.";
const LOST: &str = "OBS stopped responding. Check OBS and reconnect.";
const MAX: usize = 4 * 1024 * 1024;

pub struct Session {
    socket: WebSocket<TcpStream>,
    serial: u64,
}

pub struct Snapshot {
    pub show: Show,
    pub recording_ms: Option<u64>,
    pub paused: bool,
    pub streaming: bool,
    pub reconnecting: bool,
    pub sampled: Instant,
    pub preview: Option<RgbaImage>,
    pub programme: Option<RgbaImage>,
    pub switch: Option<Switch>,
}

// Only the pair just observed by the operator can be switched.
#[derive(Clone, Debug, PartialEq)]
pub struct Switch {
    from: String,
    to: String,
    label: String,
    collection: String,
}
impl Switch {
    pub fn label(&self) -> &str {
        &self.label
    }
}

fn digest(text: &str) -> String {
    STANDARD.encode(Sha256::digest(text.as_bytes()))
}
fn identify(auth: &Value, password: &str) -> Result<Value> {
    let mut data = json!({"rpcVersion": 1,"eventSubscriptions": 0});
    if !auth.is_null() {
        let salt = auth["salt"].as_str().ok_or(BAD)?;
        let challenge = auth["challenge"].as_str().ok_or(BAD)?;
        let secret = digest(&format!("{password}{salt}"));
        data["authentication"] = json!(digest(&format!("{secret}{challenge}")));
    }
    Ok(json!({"op":1,"d":data}))
}

fn image(data: &str) -> Option<RgbaImage> {
    let (_, payload) = data.split_once(',')?;
    let bytes = STANDARD.decode(payload).ok()?;
    let mut decoder = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1280);
    limits.max_image_height = Some(1280);
    limits.max_alloc = Some(16 * 1024 * 1024);
    decoder.limits(limits);
    Some(decoder.decode().ok()?.to_rgba8())
}

impl Session {
    pub fn connect(port: u16, password: &str) -> Result<Self> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let tcp = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(
            |_| "Open OBS and enable Tools → WebSocket Server Settings. Check the port.",
        )?;
        tcp.set_read_timeout(Some(TIMEOUT)).map_err(|_| LOST)?;
        tcp.set_write_timeout(Some(TIMEOUT)).map_err(|_| LOST)?;
        let _ = tcp.set_nodelay(true);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX))
            .max_frame_size(Some(MAX));
        let (socket, _) =
            client_with_config(format!("ws://{addr}/"), tcp, Some(config)).map_err(|_| BAD)?;
        let mut s = Self { socket, serial: 0 };
        let hello = s.read(0)?;
        s.write(identify(&hello["authentication"], password)?)?;
        s.read(2)
            .map_err(|_| "OBS could not connect. Check the WebSocket password and try again.")?;
        Ok(s)
    }

    fn read(&mut self, op: u8) -> Result<Value> {
        for _ in 0..8 {
            match self.socket.read().map_err(|_| LOST)? {
                Message::Text(t) => {
                    let mut msg: Value = serde_json::from_str(&t).map_err(|_| BAD)?;
                    if msg["op"] != op || !msg["d"].is_object() {
                        return Err(BAD);
                    }
                    return Ok(msg["d"].take());
                }
                Message::Pong(_) | Message::Ping(_) => continue,
                _ => return Err(LOST),
            }
        }
        Err(BAD)
    }

    fn write(&mut self, v: Value) -> Result<()> {
        self.socket
            .send(Message::Text(v.to_string().into()))
            .map_err(|_| LOST)
    }

    fn request(&mut self, method: &str, args: Value) -> Result<Value> {
        self.serial += 1;
        let id = self.serial.to_string();
        self.write(json!({"op":6,"d":{"requestId":id,"requestType":method,"requestData":args}}))?;
        let mut res = self.read(7)?;
        if res["requestId"] != id || res["requestType"] != method {
            return Err(BAD);
        }
        if res["requestStatus"]["result"] != true {
            return Err("OBS declined the request. Check the open collection.");
        }
        Ok(res["responseData"].take())
    }

    fn shot(&mut self, scene: &str) -> Option<RgbaImage> {
        let data = self.request("GetSourceScreenshot",json!({
            "sourceName":scene,"imageFormat":"jpg","imageWidth":640,"imageCompressionQuality":78
        })).ok()?;
        image(data["imageData"].as_str()?)
    }

    fn collection(&mut self) -> Result<String> {
        self.request("GetSceneCollectionList", json!({}))?["currentSceneCollectionName"]
            .as_str()
            .map(String::from)
            .ok_or(BAD)
    }

    pub fn snapshot(&mut self, selected: Option<&str>) -> Result<Snapshot> {
        let collection = self.collection()?;
        let list = self.request("GetSceneList", json!({}))?;
        let (mut show, switch) = plan(&list, &collection, selected)?;
        let scene = &mut show.scenes[show.preview];
        let layers = self.request("GetSceneItemList", json!({"sceneName":scene.name}))?;
        for item in layers["sceneItems"].as_array().ok_or(BAD)?.iter().rev() {
            let kind = if item["isGroup"] == true || item["sourceType"] == "OBS_SOURCE_TYPE_SCENE" {
                Kind::Nested
            } else {
                Kind::recognise(item["inputKind"].as_str().unwrap_or(""))
            };
            scene.layers.push(Layer {
                name: item["sourceName"].as_str().ok_or(BAD)?.to_owned(),
                kind,
                visible: item["sceneItemEnabled"].as_bool().ok_or(BAD)?,
            });
        }
        show.validate()?;
        let sampled = Instant::now();
        let record = self.request("GetRecordStatus", json!({}))?;
        let recording_ms = if record["outputActive"].as_bool().ok_or(BAD)? {
            Some(record["outputDuration"].as_u64().ok_or(BAD)?)
        } else {
            None
        };
        let stream = self.request("GetStreamStatus", json!({}))?;
        let programme = self.shot(&show.scenes[show.programme].name);
        let preview = if show.preview == show.programme {
            programme.clone()
        } else {
            self.shot(&show.scenes[show.preview].name)
        };
        Ok(Snapshot {
            show,
            recording_ms,
            paused: record["outputPaused"] == true,
            streaming: stream["outputActive"].as_bool().ok_or(BAD)?,
            reconnecting: stream["outputReconnecting"] == true,
            sampled,
            preview,
            programme,
            switch,
        })
    }

    /// A single explicit, confirmed switch. Never retry an uncertain write.
    pub fn take(&mut self, expected: &Switch) -> Result<()> {
        let collection = self.collection()?;
        let list = self.request("GetSceneList", json!({}))?;
        if plan(&list, &collection, Some(&expected.label))?.1.as_ref() != Some(expected) {
            return Err("OBS changed. No switch was sent. Review the latest programme.");
        }
        self.request("SetCurrentProgramScene", json!({"sceneUuid":expected.to}))
            .map_err(|_| "Switch unconfirmed. Check the picture in OBS before continuing.")?;
        Ok(())
    }
}

fn plan(list: &Value, title: &str, selected: Option<&str>) -> Result<(Show, Option<Switch>)> {
    let mut show = Show::blank(title);
    let mut scenes: Vec<_> = list["scenes"].as_array().ok_or(BAD)?.iter().collect();
    // OBS 32 numbers the bottom scene zero. Keep the same order as the Scenes dock.
    scenes.sort_by_key(|s| std::cmp::Reverse(s["sceneIndex"].as_u64()));
    for entry in &scenes {
        // Keep the exact name for subsequent requests, even with outer spaces.
        show.scenes.push(studio_core::Scene {
            name: entry["sceneName"].as_str().ok_or(BAD)?.to_owned(),
            layers: vec![],
        });
    }
    let find = |n: &str| show.scenes.iter().position(|s| s.name == n);
    show.programme = list["currentProgramSceneName"]
        .as_str()
        .and_then(find)
        .ok_or(BAD)?;
    show.preview = selected
        .and_then(find)
        .or_else(|| list["currentPreviewSceneName"].as_str().and_then(find))
        .unwrap_or(show.programme);
    show.validate()?;
    let switch = match (
        scenes[show.programme]["sceneUuid"].as_str(),
        scenes[show.preview]["sceneUuid"].as_str(),
    ) {
        (Some(from), Some(to)) if from != to && !from.is_empty() && !to.is_empty() => {
            Some(Switch {
                from: from.into(),
                to: to.into(),
                label: show.scenes[show.preview].name.clone(),
                collection: title.into(),
            })
        }
        _ => None,
    };
    Ok((show, switch))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_stable_scenes_support_switching() {
        let mut data = json!({"scenes":[{"sceneName":"B","sceneIndex":1,"sceneUuid":"b"},
            {"sceneName":"A","sceneIndex":0,"sceneUuid":"a"}],"currentProgramSceneName":"B"});
        let (s, take) = plan(&data, "Test", Some("A")).unwrap();
        assert_eq!(s.programme, 0);
        assert_eq!(take.unwrap().label(), "A");
        assert!(plan(&data, "Test", Some("Deleted")).unwrap().1.is_none());
        data["scenes"][0]["sceneUuid"] = Value::Null;
        assert!(plan(&data, "Test", Some("A")).unwrap().1.is_none());
    }
    #[test]
    fn no_password_in_identify() {
        let msg = identify(&json!({"salt":"abc","challenge":"xyz"}), "disposable").unwrap();
        assert!(!msg.to_string().contains("disposable"));
        assert_eq!(msg["d"]["authentication"].as_str().unwrap().len(), 44);
        assert!(identify(&Value::Null, "unused").unwrap()["d"]["authentication"].is_null());
    }
}
