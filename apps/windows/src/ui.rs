use crate::{
    platform::{self, Live, Result as AppResult},
    settings::{check_route, Channel, Endpoint, OutputProfile, Preset},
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
    devices: [String; 2],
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
    #[nwg_control(size:(780,570),center:true,title:"Home3undESP  •  Rear monitor",flags:"WINDOW|VISIBLE")]
    #[nwg_events(OnWindowClose: [Panel::close])]
    window: nwg::Window,
    #[nwg_layout(parent:window,spacing:4)]
    grid: nwg::GridLayout,
    #[nwg_control(text: "前方の再生音を取得")]
    #[nwg_layout_item(layout: grid, row: 0, col: 0, col_span: 2)]
    front_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 0, col: 2, col_span: 5)]
    #[nwg_events(OnComboxBoxSelection: [Panel::routing_changed])]
    front: nwg::ComboBox<String>,
    #[nwg_control(text: "更新")]
    #[nwg_layout_item(layout: grid, row: 0, col: 7, col_span: 1)]
    #[nwg_events(OnButtonClick: [Panel::refresh])]
    refresh: nwg::Button,
    #[nwg_control(text: "後方へ出力")]
    #[nwg_layout_item(layout: grid, row: 1, col: 0, col_span: 2)]
    rear_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 1, col: 2, col_span: 6)]
    #[nwg_events(OnComboxBoxSelection: [Panel::routing_changed])]
    rear: nwg::ComboBox<String>,
    #[nwg_control(text: "後方の遅延設定")]
    #[nwg_layout_item(layout:grid, row:2, col:0, col_span:2)]
    profile_label: nwg::Label,
    #[nwg_control(parent:window)]
    #[nwg_layout_item(layout:grid, row:2, col:2, col_span:6)]
    profile: nwg::ComboBox<String>,
    #[nwg_control(text: "空間処理")]
    #[nwg_layout_item(layout: grid, row: 3, col: 0, col_span: 2)]
    mode_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 3, col: 2, col_span: 3)]
    #[nwg_events(OnComboxBoxSelection: [Panel::live])]
    algorithm: nwg::ComboBox<String>,
    #[nwg_control(text: "開始")]
    #[nwg_layout_item(layout: grid, row: 3, col: 5, col_span: 2)]
    #[nwg_events(OnButtonClick: [Panel::start_audio])]
    start: nwg::Button,
    #[nwg_control(text: "停止")]
    #[nwg_layout_item(layout: grid, row: 3, col: 7, col_span: 1)]
    #[nwg_events(OnButtonClick: [Panel::stop_audio])]
    stop: nwg::Button,
    #[nwg_control(text: "後方音量")]
    #[nwg_layout_item(layout: grid, row: 4, col: 0, col_span: 2)]
    volume_label: nwg::Label,
    #[nwg_control(range: Some(0..100))]
    #[nwg_layout_item(layout: grid, row: 4, col: 2, col_span: 5)]
    #[nwg_events(OnHorizontalScroll: [Panel::live])]
    volume: nwg::TrackBar,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 4, col: 7, col_span: 1)]
    volume_value: nwg::Label,
    #[nwg_control(text: "空間効果")]
    #[nwg_layout_item(layout: grid, row: 5, col: 0, col_span: 2)]
    space_label: nwg::Label,
    #[nwg_control(range: Some(0..100))]
    #[nwg_layout_item(layout: grid, row: 5, col: 2, col_span: 5)]
    #[nwg_events(OnHorizontalScroll: [Panel::live])]
    space: nwg::TrackBar,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 5, col: 7, col_span: 1)]
    space_value: nwg::Label,
    #[nwg_control(text: "後方チャンネル")]
    #[nwg_layout_item(layout: grid, row: 6, col: 0, col_span: 2)]
    channel_label: nwg::Label,
    #[nwg_control(text: "方位角 (°)")]
    #[nwg_layout_item(layout: grid, row: 6, col: 2, col_span: 2)]
    az_label: nwg::Label,
    #[nwg_control(text: "距離 (m)")]
    #[nwg_layout_item(layout: grid, row: 6, col: 4, col_span: 1)]
    dist_label: nwg::Label,
    #[nwg_control(text: "音量倍率")]
    #[nwg_layout_item(layout: grid, row: 6, col: 5, col_span: 1)]
    trim_label: nwg::Label,
    #[nwg_control(text: "追加遅延 (ms)")]
    #[nwg_layout_item(layout: grid, row: 6, col: 6, col_span: 2)]
    delay_label: nwg::Label,
    #[nwg_control(text: "左")]
    #[nwg_layout_item(layout: grid, row: 7, col: 0, col_span: 2)]
    left_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 7, col: 2, col_span: 2)]
    left_az: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 7, col: 4, col_span: 1)]
    left_distance: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 7, col: 5, col_span: 1)]
    left_trim: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 7, col: 6, col_span: 2)]
    left_delay: nwg::TextInput,
    #[nwg_control(text: "右")]
    #[nwg_layout_item(layout: grid, row: 8, col: 0, col_span: 2)]
    right_label: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 8, col: 2, col_span: 2)]
    right_az: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 8, col: 4, col_span: 1)]
    right_distance: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 8, col: 5, col_span: 1)]
    right_trim: nwg::TextInput,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 8, col: 6, col_span: 2)]
    right_delay: nwg::TextInput,
    #[nwg_control(text: "プリセット")]
    #[nwg_layout_item(layout: grid, row: 9, col: 0, col_span: 2)]
    presets: nwg::Label,
    #[nwg_control(parent: window)]
    #[nwg_layout_item(layout: grid, row: 9, col: 2, col_span: 2)]
    slot: nwg::ComboBox<String>,
    #[nwg_control(text: "読込")]
    #[nwg_layout_item(layout: grid, row: 9, col: 4, col_span: 2)]
    #[nwg_events(OnButtonClick: [Panel::load_preset])]
    load: nwg::Button,
    #[nwg_control(text: "保存")]
    #[nwg_layout_item(layout: grid, row: 9, col: 6, col_span: 2)]
    #[nwg_events(OnButtonClick: [Panel::save_preset])]
    save: nwg::Button,
    #[nwg_control(text: "停止中")]
    #[nwg_layout_item(layout: grid, row: 10, col: 0, col_span: 8)]
    status: nwg::Label,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 11, col: 0, col_span: 8)]
    meter: nwg::Label,
    #[nwg_control(text:"FIFO / 目標")]
    #[nwg_layout_item(layout:grid,row:16,col:0,col_span:2)]
    fill_label: nwg::Label,
    #[nwg_control(parent:window,range:0..100)]
    #[nwg_layout_item(layout:grid,row:16,col:2,col_span:6)]
    fill: nwg::ProgressBar,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 12, col: 0, col_span: 8)]
    timing: nwg::Label,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout:grid, row:13, col:0, col_span:8)]
    driver: nwg::Label,
    #[nwg_control(text: "")]
    #[nwg_layout_item(layout: grid, row: 14, col: 0, col_span: 8)]
    system: nwg::Label,
    #[nwg_control(text: "Bluetooth の発音時刻は未観測です。ミラー・仮想ミキサーの転送を解除してから開始してください。")]
    #[nwg_layout_item(layout: grid, row: 15, col: 0, col_span: 8)]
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
        self.profile
            .set_collection(["標準", "Bluetooth 低遅延"].map(String::from).to_vec());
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
        let a = self.id(&self.front);
        let b = self.id(&self.rear);
        match platform::endpoints() {
            Ok(devs) => {
                let names = devs.iter().map(|d| d.name.clone()).collect::<Vec<_>>();
                *self.devices.borrow_mut() = devs;
                self.front.set_collection(names.clone());
                self.rear.set_collection(names);
                self.select(&self.front, &a);
                self.select(&self.rear, &b);
            }
            Err(e) => self.status.set_text(&e.to_string()),
        }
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
            capture: self.id(&self.front),
            output: self.id(&self.rear),
            output_profile: if self.profile.selection() == Some(1) {
                OutputProfile::Bluetooth
            } else {
                OutputProfile::Standard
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
        self.select(&self.front, &p.capture);
        self.select(&self.rear, &p.output);
        self.profile.set_selection(Some(usize::from(
            p.output_profile == OutputProfile::Bluetooth,
        )));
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
                    .set_text("読込完了。前方と後方の端点を確認してください");
            }
            Err(e) => self.status.set_text(&e.to_string()),
        }
    }
    fn live(&self) {
        self.volume_value
            .set_text(&format!("{} %", self.volume.pos()));
        self.space_value
            .set_text(&format!("{} %", self.space.pos()));
        if let Some(w) = self.worker.borrow().as_ref() {
            w.live
                .mode
                .store(self.algorithm.selection().unwrap_or(0) as u32, Relaxed);
            w.live.level.store(self.volume.pos() as u32, Relaxed);
            w.live.effect.store(self.space.pos() as u32, Relaxed);
        }
    }
    fn routing_changed(&self) {
        self.stop_audio();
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
                .ok_or("前方端点を選択してください")?;
            let b = devices
                .iter()
                .find(|d| d.id == p.output)
                .ok_or("後方端点を選択してください")?;
            check_route(a, b, &defaults)?;
            let ids = [a.id.clone(), b.id.clone()];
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
                self.status.set_text("後方モニター動作中");
            }
            Err(e) => self.status.set_text(&e.to_string()),
        }
    }
    fn geometry_enabled(&self, b: bool) {
        self.profile.set_enabled(b);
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
            "音声処理 {:.1} µs / {} frames    ホスト待ち推定 {:.1} ms    遅い起床 {} 回    滞留短縮 {} frames",
            l.dsp_ns.load(Relaxed) as f64 / 1000.,
            l.frames.load(Relaxed),
            l.host_frames.load(Relaxed) as f32 / 48.,
            l.late.load(Relaxed), l.skipped.load(Relaxed)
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
        self.driver.set_text(&format!(
            "{path}    {rate} Hz    周期 {:.2} ms    WASAPI 報告遅延 {reported}",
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
        for preset in [
            Preset::default(),
            Preset {
                level: 31,
                effect: 77,
                mode: 1,
                output_profile: OutputProfile::Standard,
                ..Preset::default()
            },
        ] {
            panel.apply(&preset);
            let actual = panel.read()?;
            if (actual.level, actual.effect, actual.mode)
                != (preset.level, preset.effect, preset.mode)
                || actual.output_profile != preset.output_profile
            {
                return Err("GUI preset readback failed".into());
            }
        }
        return Ok(());
    }
    nwg::dispatch_thread_events();
    Ok(())
}
