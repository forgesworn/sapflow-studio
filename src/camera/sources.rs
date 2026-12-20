//! Deliberate live camera switching on macOS while keeping the selected sound input active.
use super::*;
#[cfg(any(target_os = "macos", test))]
use std::sync::{Arc, Mutex, mpsc};
#[cfg(target_os = "macos")]
use studio_video::CameraSwitch;

#[cfg(any(target_os = "macos", test))]
const SWITCH_EXPLANATION: &str = "Keeps the current camera live until the next is ready, using the holding picture only if needed. Live sound continues.";

// One outstanding discovery per UI context, including across a change of
// preview. The worker only enumerates devices. It owns no camera session
// and never takes the receiver lock or changes which device is live.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone)]
struct Refresh {
    session: u64,
    result: Arc<Mutex<mpsc::Receiver<Vec<Device>>>>,
}

#[cfg(any(target_os = "macos", test))]
impl Refresh {
    fn start(
        session: u64,
        scan: impl FnOnce() -> Vec<Device> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("Studio camera discovery".into())
            .spawn(move || {
                let _ = tx.send(scan());
            })?;
        Ok(Self {
            session,
            result: Arc::new(Mutex::new(rx)),
        })
    }

    fn poll(&self, session: u64) -> Result<Option<Vec<Device>>, mpsc::TryRecvError> {
        let devices = self.result.lock().unwrap().try_recv()?;
        Ok((session == self.session).then_some(devices))
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PickerState {
    session_id: u64,
    active_id: Option<String>,
    selected_id: Option<String>,
    local_error: Option<&'static str>,
}

#[cfg(any(target_os = "macos", test))]
impl PickerState {
    fn sync_session(&mut self, session_id: u64) {
        if self.session_id != session_id {
            self.session_id = session_id;
            self.active_id = None;
            self.selected_id = None;
            self.local_error = None;
        }
    }

    fn observe_active(&mut self, active_id: &str) -> bool {
        let changed = self
            .active_id
            .as_deref()
            .is_some_and(|previous| previous != active_id);
        if self.active_id.as_deref() != Some(active_id) {
            self.active_id = Some(active_id.to_owned());
        }
        changed
    }

    fn select(&mut self, candidate_id: String, active_id: &str) -> bool {
        if candidate_id.is_empty() || candidate_id == active_id {
            return false;
        }
        self.selected_id = Some(candidate_id);
        self.local_error = None;
        true
    }

    fn reconcile(&mut self, active_id: &str, available_ids: &[&str]) {
        if let Some(selected) = self.selected_id.as_deref()
            && (selected == active_id || !available_ids.contains(&selected))
        {
            self.selected_id = None;
        }
    }

    fn target_for_switch(
        &self,
        active_id: &str,
        available_ids: &[&str],
        switching: bool,
    ) -> Option<&str> {
        if switching {
            return None;
        }
        let selected = self.selected_id.as_deref()?;
        (selected != active_id && available_ids.contains(&selected)).then_some(selected)
    }
}

#[cfg(any(target_os = "macos", test))]
fn sync_active_index<T>(
    cameras: &[T],
    active_index: &mut Option<usize>,
    active_id: &str,
    id_of: impl Fn(&T) -> &str,
) -> bool {
    if let Some(pos) = cameras.iter().position(|item| id_of(item) == active_id) {
        *active_index = Some(pos);
        true
    } else {
        false
    }
}

#[cfg(any(target_os = "macos", test))]
fn reconcile_camera_list<T>(
    current: &mut Vec<T>,
    active_index: &mut Option<usize>,
    active_id: &str,
    discovered: Vec<T>,
    id_of: impl Fn(&T) -> &str,
) {
    if let Some(pos) = discovered.iter().position(|item| id_of(item) == active_id) {
        *current = discovered;
        *active_index = Some(pos);
        return;
    }
    let preserved = current
        .iter()
        .position(|item| id_of(item) == active_id)
        .or_else(|| active_index.filter(|&i| i < current.len()))
        .map(|i| current.swap_remove(i));
    if let Some(active) = preserved {
        let mut next = Vec::with_capacity(discovered.len() + 1);
        next.push(active);
        next.extend(discovered);
        *current = next;
        *active_index = Some(0);
    } else if !discovered.is_empty() {
        *current = discovered;
        *active_index = Some(0);
    }
}

#[cfg(target_os = "macos")]
fn switch_invalidates_rehearsal(state: &CameraSwitch) -> bool {
    matches!(
        state,
        CameraSwitch::Switched { .. }
            | CameraSwitch::RolledBack { .. }
            | CameraSwitch::RollbackFailed { .. }
    )
}

#[cfg(target_os = "macos")]
fn switch_notice(state: &CameraSwitch, holding_picture: bool) -> Option<(Color32, String)> {
    match state {
        CameraSwitch::Idle => None,
        CameraSwitch::Switching { target } => Some((
            GOLD,
            match (target.as_deref(), holding_picture) {
                (Some(name), true) => {
                    format!("Switching to {name}… Holding picture active while sound continues.")
                }
                (None, true) => {
                    "Switching camera… Holding picture active while sound continues.".into()
                }
                (Some(name), false) => {
                    format!("Preparing {name}… Current camera stays live while sound continues.")
                }
                (None, false) => {
                    "Preparing next camera… Current camera stays live while sound continues.".into()
                }
            },
        )),
        CameraSwitch::Switched { camera } => Some((
            TEAL,
            match camera {
                Some(name) => format!("Switched to {name}."),
                None => "Switched camera.".into(),
            },
        )),
        CameraSwitch::Stayed { target, reason } => Some((
            GOLD,
            match (target.as_deref(), *reason) {
                (Some(name), "camera unavailable") => {
                    format!("{name} is unavailable. Staying on the current camera.")
                }
                (None, "camera unavailable") => {
                    "Selected camera is unavailable. Staying on the current camera.".into()
                }
                (Some(name), reason) => {
                    format!("Could not switch to {name} ({reason}). Staying on the current camera.")
                }
                (None, reason) => {
                    format!("Could not switch camera ({reason}). Staying on the current camera.")
                }
            },
        )),
        CameraSwitch::RolledBack { target, reason } => Some((
            GOLD,
            match target {
                Some(name) => format!(
                    "Could not switch to {name} ({reason}). Returned to the previous camera."
                ),
                None => {
                    format!("Could not switch camera ({reason}). Returned to the previous camera.")
                }
            },
        )),
        CameraSwitch::RollbackFailed { target, reason } => Some((
            GOLD,
            match target {
                Some(name) => format!(
                    "Could not switch to {name} ({reason}) or restore the previous camera. Holding picture active while sound continues."
                ),
                None => format!(
                    "Could not switch camera ({reason}) or restore the previous camera. Holding picture active while sound continues."
                ),
            },
        )),
    }
}

impl Camera {
    #[cfg(not(target_os = "macos"))]
    #[allow(dead_code)]
    pub(super) fn switcher(&mut self, _ui: &mut Ui) {}

    #[cfg(target_os = "macos")]
    pub(super) fn switcher(&mut self, ui: &mut Ui) {
        if self.video.is_none()
            || self.status.finished()
            || self.stopping()
            || self.status.error().is_some()
            || !self.status.has_audio()
            || self.status.preview == 0
        {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let session_id = session.id();
        let mut switch_state = session.camera_switch();
        let active_id = session.active_camera_id().map(str::to_owned).or_else(|| {
            self.video
                .and_then(|i| self.cameras.get(i))
                .map(|d| d.id().to_owned())
        });
        let Some(active_id) = active_id else {
            return;
        };
        let previous_video = self.video;
        sync_active_index(&self.cameras, &mut self.video, &active_id, Device::id);
        if self.video != previous_video {
            ui.ctx().request_repaint();
        }

        let state_id = Id::new("camera-switcher-state");
        let mut picker = ui
            .ctx()
            .data_mut(|d| d.get_temp::<PickerState>(state_id))
            .unwrap_or_default();
        picker.sync_session(session_id);
        let mut invalidated =
            picker.observe_active(&active_id) || switch_invalidates_rehearsal(&switch_state);

        let is_switching = switch_state.is_switching();
        let refresh_id = Id::new("camera-switcher-refresh");
        let refresh = ui.ctx().data_mut(|d| d.get_temp::<Refresh>(refresh_id));
        let mut pending = refresh.is_some();
        let failed = "Cannot refresh cameras. Keep the current input or try again.";
        if !is_switching && let Some(scan) = refresh {
            match scan.poll(session_id) {
                Err(mpsc::TryRecvError::Empty) => {
                    ui.ctx().request_repaint_after(Duration::from_millis(80));
                }
                result => {
                    pending = false;
                    ui.ctx().data_mut(|d| d.remove::<Refresh>(refresh_id));
                    match result {
                        Ok(Some(discovered)) => {
                            reconcile_camera_list(
                                &mut self.cameras,
                                &mut self.video,
                                &active_id,
                                discovered,
                                Device::id,
                            );
                            picker.local_error = None;
                        }
                        Ok(None) => {} // A result from a closed preview.
                        Err(_) if scan.session == session_id => picker.local_error = Some(failed),
                        Err(_) => {}
                    }
                }
            }
        }
        let mut refresh_clicked = false;
        let mut switch_clicked = false;

        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Switch camera");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                refresh_clicked = ui
                    .add_enabled(
                        !is_switching && !pending,
                        Button::new(if pending { "Refreshing…" } else { "Refresh" }),
                    )
                    .on_hover_text("Check for newly connected cameras or phones.")
                    .clicked();
            });
        });

        if refresh_clicked {
            match Refresh::start(session_id, || {
                studio_video::devices()
                    .into_iter()
                    .filter(|d| !d.audio)
                    .collect()
            }) {
                Ok(scan) => {
                    ui.ctx().data_mut(|d| d.insert_temp(refresh_id, scan));
                    ui.ctx().request_repaint();
                    picker.local_error = None;
                }
                Err(_) => picker.local_error = Some(failed),
            }
        }

        let available_ids: Vec<&str> = self.cameras.iter().map(Device::id).collect();
        picker.reconcile(&active_id, &available_ids);

        let other_cameras = self.cameras.iter().any(|d| d.id() != active_id);
        if other_cameras {
            let selected_label: String = picker
                .selected_id
                .as_deref()
                .and_then(|id| self.cameras.iter().find(|d| d.id() == id))
                .map_or_else(|| "Choose another camera…".to_owned(), |d| d.name.clone());

            ui.add_enabled_ui(!is_switching, |ui| {
                ComboBox::from_id_salt("camera-switch-target")
                    .width(ui.available_width())
                    .truncate()
                    .selected_text(selected_label)
                    .show_ui(ui, |ui| {
                        for device in &self.cameras {
                            let id = device.id();
                            if id == active_id {
                                ui.add_enabled_ui(false, |ui| {
                                    let _ = ui
                                        .selectable_label(true, format!("{} · live", device.name));
                                });
                            } else {
                                let chosen = picker.selected_id.as_deref() == Some(id);
                                if ui.selectable_label(chosen, &device.name).clicked() {
                                    picker.select(id.to_owned(), &active_id);
                                }
                            }
                        }
                    });
            });

            let can_switch = picker
                .target_for_switch(&active_id, &available_ids, is_switching)
                .is_some();
            switch_clicked = ui
                .add_enabled(can_switch, Button::new("Switch camera"))
                .on_hover_text(SWITCH_EXPLANATION)
                .clicked();
            ui.colored_label(DIM, SWITCH_EXPLANATION);
        } else {
            ui.colored_label(
                DIM,
                "No other camera detected. Connect a camera or phone, then refresh.",
            );
        }

        if switch_clicked
            && let Some(target_id) = picker
                .target_for_switch(&active_id, &available_ids, is_switching)
                .map(str::to_owned)
            && let Some(target_device) = self.cameras.iter().find(|d| d.id() == target_id)
        {
            match self.session.as_mut().unwrap().switch_camera(target_device) {
                Ok(()) => {
                    picker.selected_id = None;
                    picker.local_error = None;
                    let session = self.session.as_mut().unwrap();
                    switch_state = session.camera_switch();
                    if let Some(current_id) = session.active_camera_id() {
                        invalidated |= picker.observe_active(current_id);
                        sync_active_index(&self.cameras, &mut self.video, current_id, Device::id);
                    }
                    invalidated |= switch_invalidates_rehearsal(&switch_state);
                }
                Err(err) => {
                    picker.local_error = Some(err);
                }
            }
        }
        if invalidated && self.health.rehearsal.take().is_some() {
            ui.ctx().request_repaint();
        }

        if let Some(err) = picker.local_error {
            ui.colored_label(GOLD, err);
        } else if let Some((colour, text)) = switch_notice(
            &switch_state,
            self.status.camera_switching() || self.status.camera_absent(),
        ) {
            ui.colored_label(colour, text);
        }

        ui.ctx().data_mut(|d| d.insert_temp(state_id, picker));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Entry {
        id: &'static str,
        name: &'static str,
    }

    #[test]
    fn refresh_never_waits_for_discovery_or_applies_an_old_previews_list() {
        for session in [7, 8] {
            let (release, wait) = mpsc::sync_channel(1);
            let scan = Refresh::start(7, move || {
                wait.recv_timeout(Duration::from_secs(5))
                    .expect("release worker");
                Vec::new()
            })
            .unwrap();
            assert!(matches!(scan.poll(session), Err(mpsc::TryRecvError::Empty)));
            release.send(()).unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                match scan.poll(session) {
                    Ok(result) => {
                        assert_eq!(result.is_some(), session == 7);
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    _ => panic!("discovery did not finish"),
                }
            }
        }
    }

    #[test]
    fn picker_refuses_same_camera_and_requires_explicit_other_target() {
        let mut picker = PickerState::default();
        picker.sync_session(7);
        let available = ["cam-1", "cam-2", "phone-1"];

        assert!(!picker.select(String::new(), "cam-1"));
        assert!(!picker.select("cam-1".into(), "cam-1"));
        assert_eq!(picker.target_for_switch("cam-1", &available, false), None);

        assert!(picker.select("phone-1".into(), "cam-1"));
        assert_eq!(
            picker.target_for_switch("cam-1", &available, false),
            Some("phone-1")
        );
        assert_eq!(picker.target_for_switch("cam-1", &available, true), None);

        picker.reconcile("phone-1", &available);
        assert_eq!(picker.selected_id, None);
        assert_eq!(picker.target_for_switch("phone-1", &available, false), None);

        assert!(picker.select("cam-2".into(), "phone-1"));
        picker.reconcile("phone-1", &["phone-1"]);
        assert_eq!(picker.selected_id, None);

        assert!(picker.select("cam-2".into(), "cam-1"));
        picker.local_error = Some("temporary");
        picker.sync_session(8);
        assert_eq!(picker.selected_id, None);
        assert_eq!(picker.local_error, None);
    }

    #[test]
    fn reconcile_camera_list_preserves_active_camera_when_refreshed_or_absent() {
        let mut list = vec![
            Entry {
                id: "cam-1",
                name: "Built-in",
            },
            Entry {
                id: "cam-2",
                name: "USB Camera",
            },
        ];
        let mut active = Some(0);

        reconcile_camera_list(
            &mut list,
            &mut active,
            "cam-1",
            vec![
                Entry {
                    id: "phone-1",
                    name: "iPhone Continuity",
                },
                Entry {
                    id: "cam-1",
                    name: "Built-in",
                },
            ],
            |e| e.id,
        );
        assert_eq!(active, Some(1));
        assert_eq!(list[active.unwrap()].id, "cam-1");
        assert_eq!(list[active.unwrap()].name, "Built-in");
        assert_eq!(list[0].id, "phone-1");
        assert_eq!(list[0].name, "iPhone Continuity");

        // Active camera temporarily absent: preserve it so source_name stays valid.
        reconcile_camera_list(
            &mut list,
            &mut active,
            "cam-1",
            vec![Entry {
                id: "phone-1",
                name: "iPhone Continuity",
            }],
            |e| e.id,
        );
        assert_eq!(active, Some(0));
        assert_eq!(list[0].id, "cam-1");
        assert_eq!(list[0].name, "Built-in");
        assert_eq!(list[1].id, "phone-1");
        assert_eq!(list[1].name, "iPhone Continuity");

        // All cameras unplugged: keep the active placeholder intact.
        reconcile_camera_list(&mut list, &mut active, "cam-1", vec![], |e| e.id);
        assert_eq!(active, Some(0));
        assert_eq!(list[0].id, "cam-1");
        assert_eq!(list[0].name, "Built-in");

        assert!(sync_active_index(&list, &mut active, "cam-1", |e| e.id));
        assert!(!sync_active_index(&list, &mut active, "missing", |e| e.id));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn switch_notice_explains_holding_and_rollback_states() {
        assert!(SWITCH_EXPLANATION.contains("current camera live"));
        assert!(SWITCH_EXPLANATION.contains("holding picture"));
        assert_eq!(switch_notice(&CameraSwitch::Idle, false), None);

        let preparing = switch_notice(
            &CameraSwitch::Switching {
                target: Some("Stage iPhone".into()),
            },
            false,
        )
        .unwrap();
        assert_eq!(preparing.0, GOLD);
        assert!(preparing.1.contains("Stage iPhone"));
        assert!(preparing.1.contains("Current camera stays live"));

        let switching_holding = switch_notice(
            &CameraSwitch::Switching {
                target: Some("Stage iPhone".into()),
            },
            true,
        )
        .unwrap();
        assert_eq!(switching_holding.0, GOLD);
        assert!(switching_holding.1.contains("Stage iPhone"));
        assert!(switching_holding.1.contains("Holding picture"));

        let switched = switch_notice(
            &CameraSwitch::Switched {
                camera: Some("Stage iPhone".into()),
            },
            false,
        )
        .unwrap();
        assert_eq!(switched.0, TEAL);
        assert!(switched.1.contains("Stage iPhone"));

        let stayed = switch_notice(
            &CameraSwitch::Stayed {
                target: Some("Stage iPhone".into()),
                reason: "camera unavailable",
            },
            false,
        )
        .unwrap();
        assert_eq!(stayed.0, GOLD);
        assert!(stayed.1.contains("Staying on the current camera"));

        let stayed_format = switch_notice(
            &CameraSwitch::Stayed {
                target: Some("Stage iPhone".into()),
                reason: "cannot supply 720p video",
            },
            false,
        )
        .unwrap();
        assert_eq!(stayed_format.0, GOLD);
        assert!(stayed_format.1.contains("cannot supply 720p video"));
        assert!(stayed_format.1.contains("Staying on the current camera"));

        let rolled_back = switch_notice(
            &CameraSwitch::RolledBack {
                target: Some("Stage iPhone".into()),
                reason: "cannot supply 720p video",
            },
            false,
        )
        .unwrap();
        assert_eq!(rolled_back.0, GOLD);
        assert!(rolled_back.1.contains("cannot supply 720p video"));
        assert!(rolled_back.1.contains("Returned to the previous camera"));

        let failed = switch_notice(
            &CameraSwitch::RollbackFailed {
                target: Some("Stage iPhone".into()),
                reason: "camera unavailable",
            },
            true,
        )
        .unwrap();
        assert_eq!(failed.0, GOLD);
        assert!(
            failed
                .1
                .contains("Holding picture active while sound continues")
        );
    }

    #[test]
    fn picker_detects_active_camera_change_only_within_the_same_session() {
        let mut picker = PickerState::default();
        picker.sync_session(7);
        assert!(!picker.observe_active("cam-1"));
        assert!(!picker.observe_active("cam-1"));
        assert!(picker.observe_active("cam-2"));
        assert!(!picker.observe_active("cam-2"));

        // A fresh session starts with a clean baseline.
        picker.sync_session(8);
        assert!(!picker.observe_active("cam-2"));
        assert!(picker.observe_active("cam-1"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn switch_outcome_invalidates_rehearsal_only_when_camera_changed_or_interrupted() {
        assert!(!switch_invalidates_rehearsal(&CameraSwitch::Idle));
        assert!(!switch_invalidates_rehearsal(&CameraSwitch::Switching {
            target: Some("Stage iPhone".into()),
        }));
        assert!(!switch_invalidates_rehearsal(&CameraSwitch::Stayed {
            target: Some("Stage iPhone".into()),
            reason: "camera unavailable",
        }));
        assert!(switch_invalidates_rehearsal(&CameraSwitch::Switched {
            camera: Some("Stage iPhone".into()),
        }));
        assert!(switch_invalidates_rehearsal(&CameraSwitch::RolledBack {
            target: Some("Stage iPhone".into()),
            reason: "cannot supply 720p video",
        }));
        assert!(switch_invalidates_rehearsal(
            &CameraSwitch::RollbackFailed {
                target: Some("Stage iPhone".into()),
                reason: "camera unavailable",
            }
        ));
    }
}
