//! The preview and Windows spooler must agree on every page boundary.
use super::*;
pub(super) const MAX_TEXT: usize = 32 * 1024;
const MAX_PAGES: usize = 8;
const ROWS: usize = 48;

pub(super) fn layout(bytes: &[u8]) -> Option<Vec<&str>> {
    if bytes.len() > MAX_TEXT {
        return None;
    }
    let bytes = bytes.strip_suffix(&[12]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    let mut pages = Vec::new();
    let mut start = 0;
    let mut end = 0;
    for (i, row) in text.split_inclusive('\n').enumerate() {
        let line = row
            .strip_suffix("\r\n")
            .or_else(|| row.strip_suffix('\n'))
            .unwrap_or(row);
        let prefix = line.trim_start().to_ascii_uppercase();
        if i >= MAX_PAGES * ROWS
            || line.chars().count() > 72
            || !line
                .chars()
                .all(|c| matches!(c, ' '..='~' | 'А'..='я' | 'Ё' | 'ё'))
            || ["@PJL", "%!", "%PDF-", "^XA", "^XZ"]
                .iter()
                .any(|p| prefix.starts_with(p))
        {
            return None;
        }
        end += row.len();
        if (i + 1) % ROWS == 0 || end == text.len() {
            pages.push(&text[start..end]);
            start = end;
        }
    }
    Some(pages)
}

impl Selection {
    /// A preview has no outgoing commands and never carries submission consent.
    pub(crate) fn job_ui(&mut self, ui: &mut Ui, lang: Language, data: &[u8]) -> bool {
        let t = |a, b| lang.text(a, b);
        if let Some(pages) = layout(data) {
            if let Some(current) = &mut self.preview {
                *current = (*current).min(pages.len() - 1);
                let mut back = false;
                ui.horizontal_wrapped(|ui| {
                    back = ui.button(t("К очередям", "Back to queues")).clicked();
                    if ui
                        .add_enabled(
                            *current > 0,
                            egui::Button::new(t("Предыдущая", "Previous page")),
                        )
                        .clicked()
                    {
                        *current -= 1;
                    }
                    if ui
                        .add_enabled(
                            *current + 1 < pages.len(),
                            egui::Button::new(t("Следующая", "Next page")),
                        )
                        .clicked()
                    {
                        *current += 1;
                    }
                });
                ui.strong(format!(
                    "{} {} {} {}",
                    t("Страница", "Page"),
                    *current + 1,
                    t("из", "of"),
                    pages.len()
                ));
                ui.small(t(
                    "Предпросмотр текста. Задание не отправлено.",
                    "Text preview. No job has been sent.",
                ));
                let text = pages[*current].replace("\r\n", "\n");
                egui::ScrollArea::both()
                    .id_salt(("prn-preview", *current))
                    .max_height(280.)
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(egui::RichText::new(text).monospace())
                                .extend()
                                .selectable(false),
                        );
                    });
                if back {
                    self.preview = None;
                }
                return false;
            }
            if ui
                .add_enabled(
                    !self.awaiting_reply(),
                    egui::Button::new(t("Предпросмотр", "Preview")),
                )
                .clicked()
            {
                self.consent = false;
                self.preview = Some(0);
                return false;
            }
        } else {
            self.preview = None;
            ui.small(t("Для этих данных нет текстового предпросмотра. Сохраните задание в новый файл .prn.", "Text preview unavailable. Save this job to a new .prn file."));
        }
        self.ui(ui, lang, data.len())
    }
}
