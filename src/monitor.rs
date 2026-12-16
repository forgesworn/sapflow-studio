use eframe::egui::{ColorImage, Context, TextureHandle, TextureOptions};
use sapflow_studio::obs::{Session, Snapshot, Switch};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::Duration;

enum Command {
    Preview(String),
    Take(Switch),
}

pub struct Monitor {
    send: SyncSender<Command>,
    recv: Receiver<Result<Snapshot, &'static str>>,
    pub model: Option<Snapshot>,
    pub images: [Option<TextureHandle>; 2],
    pub pending: Option<String>,
    pub switching: bool,
}

impl Monitor {
    pub fn start(ctx: Context, port: u16, password: String) -> Self {
        let (send, commands) = mpsc::sync_channel(1);
        let (updates, recv) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let run = || -> Result<(), &'static str> {
                let mut obs = Session::connect(port, &password)?;
                drop(password);
                let mut selected = None;
                let mut confirming: Option<String> = None;
                loop {
                    let snapshot = obs.snapshot(selected.as_deref())?;
                    if let Some(expected) = confirming.take()
                        && snapshot.show.scenes[snapshot.show.programme].name != expected
                    {
                        return Err("Switch unconfirmed. Check OBS before continuing.");
                    }
                    if updates.send(Ok(snapshot)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                    match commands.recv_timeout(Duration::from_millis(850)) {
                        Ok(Command::Preview(scene)) => selected = Some(scene),
                        Ok(Command::Take(target)) => {
                            obs.take(&target)?;
                            confirming = Some(target.label().to_string());
                            // Allow the scene transition to reach OBS before readback.
                            std::thread::sleep(Duration::from_millis(400));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => (),
                        Err(_) => break,
                    }
                }
                Ok(())
            };
            if let Err(message) = run() {
                let _ = updates.send(Err(message));
                ctx.request_repaint();
            }
        });
        Self {
            send,
            recv,
            model: None,
            images: [None, None],
            pending: None,
            switching: false,
        }
    }

    pub fn preview(&mut self, name: String) {
        if !self.switching && self.send.try_send(Command::Preview(name.clone())).is_ok() {
            self.pending = Some(name);
        }
    }

    pub fn take(&mut self, target: Switch) -> Result<(), &'static str> {
        let name = target.label().to_owned();
        self.send
            .try_send(Command::Take(target))
            .map_err(|_| "OBS is busy. Check the programme.")?;
        self.pending = Some(name);
        self.switching = true;
        Ok(())
    }

    pub fn refresh(&mut self, ctx: &Context) -> Result<(), &'static str> {
        loop {
            let mut data = match self.recv.try_recv() {
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Err("OBS disconnected."),
                Ok(msg) => msg?,
            };
            if self.switching {
                if self.pending.as_ref() == Some(&data.show.scenes[data.show.programme].name) {
                    self.pending = None;
                    self.switching = false;
                }
            } else if self.pending.as_ref().is_some_and(|name| {
                data.show.scenes[data.show.preview].name == *name
                    || !data.show.scenes.iter().any(|s| s.name == *name)
            }) {
                self.pending = None;
            }
            let images = [data.preview.take(), data.programme.take()];
            self.images = images.map(|image| {
                image.map(|rgba| {
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    ctx.load_texture(
                        "OBS frame",
                        ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()),
                        TextureOptions::LINEAR,
                    )
                })
            });
            self.model = Some(data);
        }
        Ok(())
    }

    pub fn fresh(&self) -> bool {
        self.model
            .as_ref()
            .is_some_and(|s| s.sampled.elapsed() < Duration::from_secs(3))
    }
}
