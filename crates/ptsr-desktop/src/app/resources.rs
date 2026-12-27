//! One consent for one exact profile and attempt. Never serialized.
use super::{
    AudioScan, Dialog, Language, ProfileMeta, Protocol, PtsrApp, Ui, card, dialogs, egui, raised,
};
use crate::state::RdpOnce;
use ptsr_model::rdp::{audio::Device, card::Slot, clipboard::files::FilePolicy};

#[derive(Default)]
pub(crate) struct Selection {
    pub drive: bool,
    pub text: bool,
    pub files: FilePolicy,
    pub print: bool,
    pub playback: bool,
    pub capture: bool,
    pub devices: [Option<Device>; 2],
    pub card: Option<Slot>,
}

pub(crate) struct Form {
    target: ProfileMeta,
    epoch: u64,
    choices: Selection,
    selected: [Option<usize>; 2],
    use_card: bool,
    reader: Option<card::Choice>,
    invalid: bool,
}
impl PtsrApp {
    pub(super) fn resource_menu(&mut self, ui: &mut Ui, lang: Language) {
        let Some(p) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp) else {
            return;
        };
        if ui
            .add_enabled(
                self.ws.ready && !self.ws.offline && self.ws.challenges.is_empty(),
                raised(lang.text("RDP: локальные ресурсы…", "RDP: local resources…")),
            )
            .clicked()
        {
            let target = p.clone();
            let epoch = self.ws.book_epoch;
            let reader = self
                .provider
                .as_ref()
                .and_then(|host| host.card_catalog())
                .map(|scan| card::Choice::new(target.clone(), epoch, scan));
            ui.close();
            self.file_consent = Default::default();
            self.dialog = Some(Dialog::LocalResources(Box::new(Form {
                target,
                epoch,
                choices: Default::default(),
                selected: [None; 2],
                use_card: false,
                reader,
                invalid: false,
            })));
        }
    }
    fn request_audio_list(&mut self, ctx: &egui::Context) {
        if let Some(AudioScan::Idle(discover)) =
            self.audio_scan.take_if(|s| matches!(s, AudioScan::Idle(_)))
        {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            self.audio_scan = Some(AudioScan::Pending(rx));
            let _ = std::thread::Builder::new()
                .name("audio-catalog".into())
                .spawn(move || {
                    let _ = tx.send(discover());
                });
            ctx.request_repaint();
        }
    }
}
impl Form {
    fn current(&self, app: &PtsrApp) -> bool {
        !self.invalid
            && app.ws.ready
            && !app.ws.offline
            && app.ws.challenges.is_empty()
            && app.ws.book_epoch == self.epoch
            && app.ws.profile() == Some(&self.target)
    }
    fn valid(&self, app: &PtsrApp) -> bool {
        let c = &self.choices;
        self.current(app)
            && (!c.text || self.target.rdp_options.clipboard.advertised())
            && (!self.use_card
                || (c.card.is_some() && self.reader.is_some() && self.target.gateway.is_none()))
            && (self.use_card == c.card.is_some())
            && (!c.playback && !c.capture
                || app.system_audio_available
                    && !app.system_audio_simulated
                    && app.audio_devices.as_ref().is_some_and(|d| {
                        [(&d.playback, c.playback), (&d.capture, c.capture)]
                            .into_iter()
                            .enumerate()
                            .all(|(i, (rows, on))| {
                                !on || self.selected[i]
                                    .and_then(|idx| rows.get(idx))
                                    .zip(c.devices[i].as_ref())
                                    .is_some_and(|(a, b)| a.same_registration(b))
                            })
                    }))
    }
    pub(super) fn connect(self, app: &mut PtsrApp) {
        if self.valid(app) {
            app.ws
                .confirm_rdp_once(self.target, RdpOnce::Resources(Box::new(self.choices)));
        }
    }
    pub(super) fn ui(&mut self, app: &mut PtsrApp, ui: &mut Ui, lang: Language) -> bool {
        let t = |a, b| lang.text(a, b);
        ui.heading(t("Локальные ресурсы RDP", "RDP local resources"));
        if !self.current(app) {
            self.invalid = true;
            self.reader = None;
            self.choices = Default::default();
            ui.label(t(
                "Профиль изменён. Откройте окно заново.",
                "Profile changed. Reopen this window.",
            ));
            return false;
        }
        let p = &self.target;
        ui.strong(&p.name);
        ui.label(format!("{}@{}:{}", p.username, p.host, p.port));
        if let Some(g) = p.rdp_options.rd_gateway
            && let Some((host, port, _)) = g.parts()
        {
            ui.label(format!("RD Gateway: {host}:{port} · {}", g.identity()));
        }
        ui.small(t(
            "Только на один вход. Если ничего не выбрать — сеанс без локальных ресурсов.",
            "One login only. Leave everything off for a session without local resources.",
        ));
        let c = &mut self.choices;
        egui::ScrollArea::vertical().id_salt("resources-list").max_height((ui.ctx().content_rect().height()-245.).clamp(72.,475.)).show(ui,|ui| {
            ui.separator();ui.strong(t("Обмен данными","Data sharing"));
            ui.add_enabled(p.rdp_options.clipboard.advertised(),egui::Checkbox::new(&mut c.text,t("Текст — по направлениям из профиля","Text — profile directions only")));
            ui.add(egui::Checkbox::new(&mut c.drive,t("Диск P: — только ранее разрешённая папка или файл","Drive P: — previously authorized folder or file only")));
            ui.checkbox(&mut c.files.send,t("Файлы с этого компьютера на сервер","Files from this computer to server"));
            ui.checkbox(&mut c.files.receive,t("Файлы с сервера на этот компьютер","Files from server to this computer"));
            ui.add(egui::Checkbox::new(&mut c.print,t("Принять задание печати с предпросмотром","Receive a print job with preview")));
            if let Some(reader)=&mut self.reader {
                ui.separator();ui.strong(t("Приложения удалённого сеанса","Remote applications"));
                if ui.add_enabled(p.gateway.is_none(),egui::Checkbox::new(&mut self.use_card,t("Доступ к одной карте PC/SC","Access to one PC/SC card"))).changed(){reader.clear();}
                ui.small(t("Карта, P: и печать разрешаются независимо. Способ входа не меняется.","Card, drive and printing are independent. Sign-in remains unchanged."));
                c.card=if self.use_card {ui.label(t("Доверяйте только проверенному серверу. Документ подписывает удалённая программа. PIN здесь не вводится.","Only allow trusted servers. Sign in the remote app. Do not enter a PIN here."));reader.pick_only(ui,lang)} else {None};
            }
            ui.separator();ui.strong(t("Звук","Audio"));
            if matches!(app.audio_scan,Some(AudioScan::Complete)) && let Some(scan)=app.audio_refresh.clone() && ui.button(t("Обновить устройства звука","Refresh audio devices")).clicked() {
                self.selected=[None,None]; c.devices=[None,None]; c.capture=false; c.playback=false;
                app.system_audio_available=false; app.audio_devices=None;
                app.audio_scan=Some(AudioScan::Idle(Box::new(move || scan())));
                app.request_audio_list(ui.ctx());
            }
            match &app.audio_scan {
                Some(AudioScan::Idle(_)) => {if ui.button(t("Выбрать устройства звука…","Choose audio devices…")).clicked(){app.request_audio_list(ui.ctx());}},
                Some(AudioScan::Pending(_)) => {ui.label(t("Получение списка…","Loading devices…"));ui.ctx().request_repaint_after(std::time::Duration::from_millis(50));},
                _ => if let Some(list)=&app.audio_devices && app.system_audio_available && !app.system_audio_simulated {
                    for (i,(rows,enabled,label)) in [(&list.playback,&mut c.playback,t("Воспроизводить звук сервера","Play server audio")),(&list.capture,&mut c.capture,t("Микрофон — сервер сможет записывать звук","Microphone — server may record audio"))].into_iter().enumerate(){
                        let choice=&mut self.selected[i];let before=*choice;
                        egui::ComboBox::from_id_salt(("audio-once",i)).selected_text(choice.and_then(|n|rows.get(n)).map_or(t("Выберите устройство","Select device"),|d|d.label())).show_ui(ui,|ui|{
                            for (n,item) in rows.iter().enumerate(){ui.selectable_value(choice,Some(n),format!("{}. {}",n+1,item.label()));}
                        });
                        if before!=*choice{*enabled=false;}
                        let d=choice.and_then(|n|rows.get(n));ui.add_enabled(d.is_some(),egui::Checkbox::new(enabled,label));
                        c.devices[i]=d.filter(|_|*enabled).cloned();
                    }
                } else {ui.small(t("Системные устройства недоступны.","No system devices available."));},
            }
            ui.small(t("Экспериментальный USB подключается отдельно.","Experimental USB requires a separate connection."));
        });
        ui.separator();
        let id = (
            self.epoch,
            c.text,
            c.drive,
            c.print,
            c.files.send,
            c.files.receive,
            self.selected,
            c.playback,
            c.capture,
            (
                self.use_card,
                self.reader.as_ref().map(card::Choice::confirmation_id),
            ),
            c.card
                .as_ref()
                .map(|s| (s.name().to_owned(), s.generation())),
        );
        ui.push_id(id, |ui| {
            dialogs::security_clicked(&ui.add_enabled(
                self.valid(app),
                egui::Button::new(t(
                    "Подключить выбранное разово",
                    "Connect once with selection",
                )),
            ))
        })
        .inner
    }
}
