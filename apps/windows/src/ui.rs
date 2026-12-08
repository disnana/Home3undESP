use crate::{
    platform::{self, Live, Result as AppResult},
    settings::{check_route, Channel, Endpoint, OutputProfile, Preset, Routing},
};
use native_windows_derive::NwgUi;
use native_windows_gui::{self as nwg, NativeUi};
use std::{
    cell::RefCell,
    env, fs,
    path::PathBuf,
    sync::{atomic::Ordering::Relaxed, Arc},
    thread,
    time::{Duration, Instant},
};

struct Worker {
    live: Arc<Live>,
    thread: thread::JoinHandle<std::result::Result<(), String>>,
    devices: Vec<String>,
    defaults: [String; 3],
    stop_reason: Option<String>,
    next_route_check: Instant,
}

fn set_slider(slider: &nwg::TrackBar, percent: u32) {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::{Controls::TBM_SETPOS, WindowsAndMessaging::SendMessageW},
    };
    let hwnd = slider.handle.hwnd().expect("initialized trackbar");
    // The GUI thread owns this live control. TBM_SETPOS takes a value, no pointer.
    // Apply both sliders before publishing the new preset to the audio thread.
    unsafe {
        SendMessageW(
            HWND(hwnd.cast()),
            TBM_SETPOS,
            WPARAM(1),
            LPARAM(percent as isize),
        )
    };
}

#[derive(Default, NwgUi)]
pub struct Panel {
    #[nwg_control(size:(804,664),center:true,title:"Home3undESP",flags:"WINDOW|VISIBLE")]
    #[nwg_events(OnWindowClose: [Panel::close])]
    window: nwg::Window,
    #[nwg_layout(parent:window,spacing:4)]
    grid: nwg::GridLayout,
    #[nwg_control(text: "再生モード")]
    #[nwg_layout_item(layout:grid,row:0,col:0,col_span:2)]
    routing_label: nwg::Label,
    #[nwg_control(parent:window)]
    #[nwg_layout_item(layout:grid,row:0,col:2,col_span:3)]
    #[nwg_events(OnComboxBoxSelection: [Panel::routing_changed])]
    routing: nwg::ComboBox<String>,
    #[nwg_control(text: "前方へ出力")]
    #[nwg_layout_item(layout:grid,row:2,col:0,col_span:2)]
    front_label: nwg::Label,
    #[nwg_control(parent:window)]
    #[nwg_layout_item(layout:grid,row:2,col:2,col_span:6)]
    #[nwg_events(OnComboxBoxSelection: [Panel::routing_changed])]
    front_output: nwg::ComboBox<String>,
    #[nwg_control(text: "前方の追加遅延")]
    #[nwg_layout_item(layout:grid,row:5,col:0,col_span:2)]
    front_delay_label: nwg::Label,
    #[nwg_control(range:Some(0..500))]
    #[nwg_layout_item(layout:grid,row:5,col:2,col_span:5)]
    #[nwg_events(OnHorizontalScroll: [Panel::live])]
    front_delay: nwg::TrackBar,
    #[nwg_control(text:"")]
    #[nwg_layout_item(layout:grid,row:5,col:7)]
    front_delay_value: nwg::Label,
    #[nwg_control(text:"前方音量")]
    #[nwg_layout_item(layout:grid,row:6,col:0,col_span:2)]
    front_volume_label: nwg::Label,
    #[nwg_control(range:Some(0..100))]
    #[nwg_layout_item(layout:grid,row:6,col:2,col_span:5)]
    #[nwg_events(OnHorizontalScroll: [Panel::live])]
    front_volume: nwg::TrackBar,
    #[nwg_control(text:"")]
    #[nwg_layout_item(layout:grid,row:6,col:7)]
    front_volume_value: nwg::Label,
    #[nwg_control(parent:window)]
    #[nwg_layout_item(layout:grid,row:7,col:6,col_span:2)]
    #[nwg_events(OnComboxBoxSelection: [Panel::live])]
    rear_boost: nwg::ComboBox<String>,
    #[nwg_control(text: "取り込み元")]
    #[nwg_layout_item(layout: grid, row: 1, col: 0, col_span: 2)]
    source_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 1, col: 2, col_span: 5)]
    #[nwg_events(OnComboxBoxSelection: [Panel::routing_changed])]
    source: nwg::ComboBox<String>,
    #[nwg_control(text: "更新")]
    #[nwg_layout_item(layout: grid, row: 1, col: 7, col_span: 1)]
    #[nwg_events(OnButtonClick: [Panel::refresh])]
    refresh: nwg::Button,
    #[nwg_control(text: "後方へ出力")]
    #[nwg_layout_item(layout: grid, row: 3, col: 0, col_span: 2)]
    rear_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 3, col: 2, col_span: 6)]
    #[nwg_events(OnComboxBoxSelection: [Panel::routing_changed])]
    rear: nwg::ComboBox<String>,
    #[nwg_control(text: "出力設定")]
    #[nwg_layout_item(layout:grid, row: 0, col:5, col_span:1)]
    profile_label: nwg::Label,
    #[nwg_control(parent:window)]
    #[nwg_layout_item(layout:grid, row: 0, col:6, col_span:2)]
    profile: nwg::ComboBox<String>,
    #[nwg_control(text: "空間処理")]
    #[nwg_layout_item(layout: grid, row: 4, col: 0, col_span: 2)]
    mode_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 4, col: 2, col_span: 3)]
    #[nwg_events(OnComboxBoxSelection: [Panel::live])]
    algorithm: nwg::ComboBox<String>,
    #[nwg_control(text: "開始")]
    #[nwg_layout_item(layout: grid, row: 4, col: 5, col_span: 2)]
    #[nwg_events(OnButtonClick: [Panel::start_audio])]
    start: nwg::Button,
    #[nwg_control(text: "停止")]
    #[nwg_layout_item(layout: grid, row: 4, col: 7, col_span: 1)]
    #[nwg_events(OnButtonClick: [Panel::stop_audio])]
    stop: nwg::Button,
    #[nwg_control(text: "後方音量")]
    #[nwg_layout_item(layout: grid, row: 7, col: 0, col_span: 2)]
    volume_label: nwg::Label,
    #[nwg_control(range: Some(0..100))]
    #[nwg_layout_item(layout: grid, row: 7, col: 2, col_span: 3)]
    #[nwg_events(OnHorizontalScroll: [Panel::live])]
    volume: nwg::TrackBar,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 7, col: 5, col_span: 1)]
    volume_value: nwg::Label,
    #[nwg_control(text: "空間効果")]
    #[nwg_layout_item(layout: grid, row: 8, col: 0, col_span: 2)]
    space_label: nwg::Label,
    #[nwg_control(range: Some(0..100))]
    #[nwg_layout_item(layout: grid, row: 8, col: 2, col_span: 5)]
    #[nwg_events(OnHorizontalScroll: [Panel::live])]
    space: nwg::TrackBar,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 8, col: 7, col_span: 1)]
    space_value: nwg::Label,
    #[nwg_control(text: "後方チャンネル")]
    #[nwg_layout_item(layout: grid, row: 9, col: 0, col_span: 2)]
    channel_label: nwg::Label,
    #[nwg_control(text: "方位角 (°)")]
    #[nwg_layout_item(layout: grid, row: 9, col: 2, col_span: 2)]
    az_label: nwg::Label,
    #[nwg_control(text: "距離 (m)")]
    #[nwg_layout_item(layout: grid, row: 9, col: 4, col_span: 1)]
    dist_label: nwg::Label,
    #[nwg_control(text: "音量倍率")]
    #[nwg_layout_item(layout: grid, row: 9, col: 5, col_span: 1)]
    trim_label: nwg::Label,
    #[nwg_control(text: "追加遅延 (ms)")]
    #[nwg_layout_item(layout: grid, row: 9, col: 6, col_span: 2)]
    delay_label: nwg::Label,
    #[nwg_control(text: "左")]
    #[nwg_layout_item(layout: grid, row: 10, col: 0, col_span: 2)]
    left_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 10, col: 2, col_span: 2)]
    left_az: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 10, col: 4, col_span: 1)]
    left_distance: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 10, col: 5, col_span: 1)]
    left_trim: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 10, col: 6, col_span: 2)]
    left_delay: nwg::TextInput,
    #[nwg_control(text: "右")]
    #[nwg_layout_item(layout: grid, row: 11, col: 0, col_span: 2)]
    right_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 11, col: 2, col_span: 2)]
    right_az: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 11, col: 4, col_span: 1)]
    right_distance: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 11, col: 5, col_span: 1)]
    right_trim: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 11, col: 6, col_span: 2)]
    right_delay: nwg::TextInput,
    #[nwg_control(text: "プリセット")]
    #[nwg_layout_item(layout: grid, row: 12, col: 0, col_span: 2)]
    presets: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 12, col: 2, col_span: 2)]
    slot: nwg::ComboBox<String>,
    #[nwg_control(text: "読込")]
    #[nwg_layout_item(layout: grid, row: 12, col: 4, col_span: 2)]
    #[nwg_events(OnButtonClick: [Panel::load_preset])]
    load: nwg::Button,
    #[nwg_control(text: "保存")]
    #[nwg_layout_item(layout: grid, row: 12, col: 6, col_span: 2)]
    #[nwg_events(OnButtonClick: [Panel::save_preset])]
    save: nwg::Button,
    #[nwg_control(text: "停止中")]
    #[nwg_layout_item(layout: grid, row: 13, col: 0, col_span: 8)]
    status: nwg::Label,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 14, col: 0, col_span: 8)]
    meter: nwg::Label,
    #[nwg_control(text:"FIFO / 目標")]
    #[nwg_layout_item(layout:grid,row: 17,col:5,col_span:1)]
    fill_label: nwg::Label,
    #[nwg_control(parent:window,range:0..100)]
    #[nwg_layout_item(layout:grid,row: 17,col:6,col_span:2)]
    fill: nwg::ProgressBar,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 15, col: 0, col_span: 8)]
    timing: nwg::Label,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout:grid, row: 16, col:0, col_span:8)]
    driver: nwg::Label,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 17, col: 0, col_span: 5)]
    system: nwg::Label,
    #[nwg_control(text: "Bluetooth の発音時刻は未観測です。ミラー・仮想ミキサーの転送を解除してから開始してください。")]
    #[nwg_layout_item(layout: grid, row: 18, col: 0, col_span: 8)]
    notice: nwg::Label,
    #[nwg_control(parent:window,interval:Duration::from_millis(250),active:true)]
    #[nwg_events(OnTimerTick: [Panel::tick])]
    timer: nwg::AnimationTimer,
    devices: RefCell<Vec<Endpoint>>,
    worker: RefCell<Option<Worker>>,
    last_cpu: RefCell<Option<(Instant, u64)>>,
}

impl Panel {
    fn init(&self) {
        self.stop.set_enabled(false);
        self.routing.set_collection(
            ["後方のみ（前方は PC から）", "前後 2 出力（同期調整）"]
                .map(String::from)
                .to_vec(),
        );
        self.rear_boost.set_collection(
            (0..=crate::settings::MAX_REAR_DB)
                .map(|db| format!("後方補正 +{db} dB"))
                .collect(),
        );
        self.profile.set_collection(
            ["標準", "Bluetooth 低遅延", "Bluetooth 安定"]
                .map(String::from)
                .to_vec(),
        );
        self.algorithm.set_collection(
            ["効果オフ", "Mid / Side", "適応型 2 バンド"]
                .map(String::from)
                .to_vec(),
        );
        self.slot
            .set_collection(["A", "B", "C"].map(String::from).to_vec());
        self.slot.set_selection(Some(0));
        self.refresh();
        self.apply(&Preset::default());
        if self.path().is_ok_and(|p| p.exists()) {
            self.load_preset();
        }
    }
    fn path(&self) -> AppResult<PathBuf> {
        let slot = ["A", "B", "C"][self.slot.selection().unwrap_or(0)];
        Ok(
            PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA がありません")?)
                .join("Home3undESP")
                .join(format!("preset-{slot}.json")),
        )
    }
    fn id(&self, combo: &nwg::ComboBox<String>) -> String {
        combo
            .selection()
            .and_then(|i| self.devices.borrow().get(i).map(|d| d.id.clone()))
            .unwrap_or_default()
    }
    fn select(&self, combo: &nwg::ComboBox<String>, id: &str) {
        combo.set_selection(self.devices.borrow().iter().position(|d| d.id == id));
    }
    fn refresh(&self) {
        self.stop_audio();
        match platform::endpoints() {
            Ok(devices) => self.replace_devices(devices),
            Err(e) => self.status.set_text(&e.to_string()),
        }
    }
    fn replace_devices(&self, devs: Vec<Endpoint>) {
        let a = self.id(&self.source);
        let b = self.id(&self.rear);
        let f = self.id(&self.front_output);
        let labels = devs.iter().map(|d| d.label(&devs)).collect::<Vec<_>>();
        *self.devices.borrow_mut() = devs;
        self.source.set_collection(labels.clone());
        self.front_output.set_collection(labels.clone());
        self.rear.set_collection(labels);
        self.select(&self.source, &a);
        self.select(&self.front_output, &f);
        self.select(&self.rear, &b);
    }
    fn read(&self) -> AppResult<Preset> {
        let channel = |a: &nwg::TextInput,
                       d: &nwg::TextInput,
                       t: &nwg::TextInput,
                       ms: &nwg::TextInput|
         -> AppResult<Channel> {
            Ok(Channel {
                azimuth: a.text().trim().parse()?,
                distance: d.text().trim().parse()?,
                trim: t.text().trim().parse()?,
                delay_ms: ms.text().trim().parse()?,
            })
        };
        let p = Preset {
            capture: self.id(&self.source),
            routing: if self.dual() {
                Routing::FrontAndRear
            } else {
                Routing::RearOnly
            },
            front_output: self.id(&self.front_output),
            front_delay_ms: self.front_delay.pos() as u32,
            front_level: self.front_volume.pos() as u32,
            rear_boost_db: self.rear_boost.selection().unwrap_or(0) as u32,
            output: self.id(&self.rear),
            output_profile: match self.profile.selection() {
                Some(1) => OutputProfile::Bluetooth,
                Some(2) => OutputProfile::BluetoothStable,
                _ => OutputProfile::Standard,
            },
            mode: self.algorithm.selection().unwrap_or(0),
            level: self.volume.pos() as u32,
            effect: self.space.pos() as u32,
            channels: [
                channel(
                    &self.left_az,
                    &self.left_distance,
                    &self.left_trim,
                    &self.left_delay,
                )?,
                channel(
                    &self.right_az,
                    &self.right_distance,
                    &self.right_trim,
                    &self.right_delay,
                )?,
            ],
        };
        p.routes()?;
        Ok(p)
    }
    fn apply(&self, p: &Preset) {
        self.routing
            .set_selection(Some(usize::from(p.routing == Routing::FrontAndRear)));
        self.select(&self.front_output, &p.front_output);
        set_slider(&self.front_delay, p.front_delay_ms);
        set_slider(&self.front_volume, p.front_level);
        self.rear_boost
            .set_selection(Some(p.rear_boost_db as usize));
        self.update_routing_controls();
        self.select(&self.source, &p.capture);
        self.select(&self.rear, &p.output);
        self.profile.set_selection(Some(match p.output_profile {
            OutputProfile::Standard => 0,
            OutputProfile::Bluetooth => 1,
            OutputProfile::BluetoothStable => 2,
        }));
        self.algorithm.set_selection(Some(p.mode));
        set_slider(&self.volume, p.level);
        set_slider(&self.space, p.effect);
        for (c, [a, d, t, ms]) in p.channels.iter().zip([
            [
                &self.left_az,
                &self.left_distance,
                &self.left_trim,
                &self.left_delay,
            ],
            [
                &self.right_az,
                &self.right_distance,
                &self.right_trim,
                &self.right_delay,
            ],
        ]) {
            a.set_text(&c.azimuth.to_string());
            d.set_text(&c.distance.to_string());
            t.set_text(&c.trim.to_string());
            ms.set_text(&c.delay_ms.to_string());
        }
        self.live();
    }
    fn save_preset(&self) {
        let save = || -> AppResult<()> {
            let p = self.read()?;
            let path = self.path()?;
            fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
            fs::write(&tmp, serde_json::to_vec_pretty(&p)?)?;
            fs::rename(tmp, path)?;
            Ok(())
        };
        match save() {
            Ok(()) => self.status.set_text("プリセットを保存しました"),
            Err(e) => self.status.set_text(&e.to_string()),
        }
    }
    fn load_preset(&self) {
        if self.worker.borrow().is_some() {
            self.status
                .set_text("停止後にプリセットを読み込んでください");
            return;
        }
        let load = || -> AppResult<Preset> {
            let p: Preset = serde_json::from_slice(&fs::read(self.path()?)?)?;
            p.routes()?;
            Ok(p)
        };
        match load() {
            Ok(p) => {
                self.apply(&p);
                self.status
                    .set_text("読込完了。取り込み元と出力先を確認してください");
            }
            Err(e) => self.status.set_text(&e.to_string()),
        }
    }
    fn live(&self) {
        self.front_delay_value
            .set_text(&format!("{} ms", self.front_delay.pos()));
        self.front_volume_value
            .set_text(&format!("{} %", self.front_volume.pos()));
        self.volume_value
            .set_text(&format!("{} %", self.volume.pos()));
        self.space_value
            .set_text(&format!("{} %", self.space.pos()));
        if let Some(w) = self.worker.borrow().as_ref() {
            w.live
                .mode
                .store(self.algorithm.selection().unwrap_or(0) as u32, Relaxed);
            w.live
                .front_delay_ms
                .store(self.front_delay.pos() as u32, Relaxed);
            w.live
                .front_level
                .store(self.front_volume.pos() as u32, Relaxed);
            w.live
                .rear_boost_db
                .store(self.rear_boost.selection().unwrap_or(0) as u32, Relaxed);
            w.live.level.store(self.volume.pos() as u32, Relaxed);
            w.live.effect.store(self.space.pos() as u32, Relaxed);
        }
    }
    fn dual(&self) -> bool {
        self.routing.selection() == Some(1)
    }
    fn update_routing_controls(&self) {
        let on = self.dual();
        self.front_output.set_enabled(on);
        self.front_delay.set_enabled(on);
        self.front_volume.set_enabled(on);
        self.notice.set_text(if on {
            "別の端点へ PC 音声を送り、前後へのミラーを解除してください。後方が遅ければ前方の追加遅延を上げます。"
        } else {
            "前方は PC の通常再生です。ミラー転送を解除してください。Bluetooth スピーカーの発音時刻は未観測です。"
        });
    }
    fn routing_changed(&self) {
        self.stop_audio();
        self.update_routing_controls();
    }
    fn start_audio(&self) {
        if self.worker.borrow().is_some() {
            return;
        }
        let start = || -> AppResult<Worker> {
            let p = self.read()?;
            let defaults = platform::defaults()?;
            let devices = self.devices.borrow();
            let a = devices
                .iter()
                .find(|d| d.id == p.capture)
                .ok_or("取り込み元を選択してください")?;
            let b = devices
                .iter()
                .find(|d| d.id == p.output)
                .ok_or("後方端点を選択してください")?;
            let front = if p.routing == Routing::FrontAndRear {
                Some(
                    devices
                        .iter()
                        .find(|d| d.id == p.front_output)
                        .ok_or("前方出力を選択してください")?,
                )
            } else {
                None
            };
            check_route(a, b, front, &defaults)?;
            let mut ids = vec![a.id.clone(), b.id.clone()];
            if let Some(f) = front {
                ids.push(f.id.clone());
            }
            let live = Arc::new(Live::new(&p));
            let l = Arc::clone(&live);
            let expected = defaults.clone();
            let thread = thread::Builder::new()
                .name("WASAPI".into())
                .spawn(move || platform::play(&p, &l, &expected).map_err(|e| e.to_string()))?;
            Ok(Worker {
                live,
                thread,
                devices: ids,
                defaults,
                stop_reason: None,
                next_route_check: Instant::now() + Duration::from_secs(2),
            })
        };
        match start() {
            Ok(w) => {
                *self.worker.borrow_mut() = Some(w);
                self.geometry_enabled(false);
                self.status.set_text(if self.dual() {
                    "前後 2 出力で再生中"
                } else {
                    "後方モニター動作中"
                });
            }
            Err(e) => self.status.set_text(&e.to_string()),
        }
    }
    fn geometry_enabled(&self, b: bool) {
        self.start.set_enabled(b);
        self.stop.set_enabled(!b);
        self.profile.set_enabled(b);
        self.routing.set_enabled(b);
        for edit in [
            &self.left_az,
            &self.left_distance,
            &self.left_trim,
            &self.left_delay,
            &self.right_az,
            &self.right_distance,
            &self.right_trim,
            &self.right_delay,
        ] {
            edit.set_enabled(b);
        }
    }
    fn stop_audio(&self) {
        if let Some(w) = self.worker.borrow().as_ref() {
            w.live.stop.store(true, Relaxed);
        }
    }
    fn close(&self) {
        self.stop_audio();
        if let Some(w) = self.worker.borrow_mut().take() {
            let _ = w.thread.join();
        }
        nwg::stop_thread_dispatch();
    }
    fn tick(&self) {
        if let Some(usage) = h3_metrics::sample() {
            let (cpu, bytes) = (usage.cpu_100ns, usage.resident_bytes);
            let now = Instant::now();
            if let Some((t, c)) = self.last_cpu.replace(Some((now, cpu))) {
                self.system.set_text(&format!(
                    "プロセス CPU {:.1} % (1 コア基準)    RAM {:.1} MiB",
                    cpu.saturating_sub(c) as f64 / 100_000. / (now - t).as_secs_f64(),
                    bytes as f64 / 1048576.
                ));
            }
        }
        let mut state = self.worker.borrow_mut();
        let Some(w) = state.as_mut() else {
            return;
        };
        if w.thread.is_finished() {
            let w = state.take().unwrap();
            let result = w
                .thread
                .join()
                .unwrap_or_else(|_| Err("音声スレッドが停止しました".into()));
            self.geometry_enabled(true);
            self.status.set_text(
                &result
                    .err()
                    .or(w.stop_reason)
                    .unwrap_or_else(|| "停止中".into()),
            );
            self.fill.set_pos(0);
            self.meter.set_text("");
            self.timing.set_text("");
            self.driver.set_text("");
            return;
        }
        if !w.live.stop.load(Relaxed) && Instant::now() >= w.next_route_check {
            w.next_route_check = Instant::now() + Duration::from_secs(2);
            if platform::defaults().ok().as_ref() != Some(&w.defaults)
                || !w.devices.iter().all(|d| platform::active(d))
            {
                w.stop_reason =
                    Some("端点または既定経路が変わりました。再選択して開始してください".into());
                w.live.stop.store(true, Relaxed);
            }
        }
        let l = &w.live;
        self.fill
            .set_pos((l.queued.load(Relaxed) * 100 / l.target.load(Relaxed).max(1)).min(100));
        self.meter.set_text(&format!("FIFO {} / 目標 {} (48 kHz)    提出済 {} frames    補正 {:+} ppm    欠乏 / 超過 / 不連続 {} / {} / {}",
            l.queued.load(Relaxed),
            l.target.load(Relaxed),
            l.padding.load(Relaxed),
            l.ppm.load(Relaxed),
            l.underruns.load(Relaxed),
            l.overruns.load(Relaxed),
            l.gaps.load(Relaxed),
        ));
        self.timing.set_text(&format!(
            "DSP {:.1} µs / {} frames    後方ホスト待ち推定 {:.1} ms    遅い起床 {} 回    無音短縮 / 溢れ破棄 {} / {} frames",
            l.dsp_ns.load(Relaxed) as f64 / 1000.,
            l.frames.load(Relaxed),
            l.host_frames.load(Relaxed) as f32 / 48.,
            l.late.load(Relaxed), l.skipped.load(Relaxed), l.overflow_dropped.load(Relaxed)
        ));
        let path = match l.path.load(Relaxed) {
            1 => "標準共有",
            2 => "IAudioClient3",
            3 => "ネイティブ共有",
            4 => "互換共有",
            _ => "初期化中",
        };
        let rate = l.rate.load(Relaxed);
        let reported = match l.stream_latency_us.load(Relaxed) {
            u32::MAX => "未報告".to_owned(),
            us => format!("{:.1} ms", us as f32 / 1000.),
        };
        let front = if self.dual() {
            format!(
                "    前方 {} Hz  ホスト待ち推定 {:.1} ms・欠乏 {} 回",
                l.front_rate.load(Relaxed),
                l.front_host_frames.load(Relaxed) as f32 / 48.,
                l.front_underruns.load(Relaxed)
            )
        } else {
            String::new()
        };
        self.driver.set_text(&format!(
            "後方 {path}  {rate} Hz  周期 {:.2} ms  WASAPI 報告 {reported}{front}",
            1000. * l.period.load(Relaxed) as f32 / rate as f32
        ));
    }
}
pub fn run() -> AppResult<()> {
    let _apt = platform::Apartment::new(windows::Win32::System::Com::COINIT_APARTMENTTHREADED)?;
    nwg::init()?;
    nwg::Font::set_global_family("Segoe UI")?;
    let panel = Panel::build_ui(Default::default())?;
    panel.init();
    if env::args().any(|v| v == "--self-test") {
        h3_metrics::sample().ok_or("process statistics unavailable")?;
        platform::endpoints()?;
        // Exercise the live Win32 controls on CI even without attached devices.
        let [source, front, rear] =
            ["capture-id", "output-id-A", "output-id-B"].map(|id| Endpoint {
                id: id.into(),
                name: "Endpoint".into(),
                container: None,
            });
        panel.replace_devices(vec![source.clone(), front.clone(), rear.clone()]);
        for preset in [
            Preset::default(),
            Preset {
                routing: Routing::FrontAndRear,
                capture: source.id.clone(),
                front_output: front.id.clone(),
                output: rear.id.clone(),
                front_delay_ms: 173,
                front_level: 43,
                rear_boost_db: 7,
                level: 31,
                effect: 77,
                mode: 1,
                output_profile: OutputProfile::BluetoothStable,
                ..Preset::default()
            },
        ] {
            panel.apply(&preset);
            let dual = preset.routing == Routing::FrontAndRear;
            if panel.read()? != preset
                || panel.front_output.enabled() != dual
                || panel.front_delay.enabled() != dual
                || panel.front_volume.enabled() != dual
            {
                return Err("GUI preset readback failed".into());
            }
            if dual {
                panel.replace_devices(vec![rear.clone(), source.clone(), front.clone()]);
                if panel.read()? != preset {
                    return Err("endpoint selection changed after reordering".into());
                }
            }
        }
        panel.replace_devices(vec![source.clone(), rear.clone()]);
        panel.replace_devices(vec![front, rear.clone(), source.clone()]);
        if !panel.id(&panel.front_output).is_empty()
            || panel.id(&panel.source) != source.id
            || panel.id(&panel.rear) != rear.id
        {
            return Err("unexpected output selected after reconnect".into());
        }
        return Ok(());
    }
    nwg::dispatch_thread_events();
    Ok(())
}
