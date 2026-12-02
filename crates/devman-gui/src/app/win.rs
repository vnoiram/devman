//! Dialog windows that become real OS windows (so they can be moved outside
//! the main window). Falls back to an embedded `egui::Window` where the
//! backend cannot create extra native windows.

use eframe::egui;

pub(super) struct Win<'a> {
    title: String,
    size: [f32; 2],
    open: Option<&'a mut bool>,
}

impl<'a> Win<'a> {
    pub fn new(title: impl Into<String>) -> Self {
        Self { title: title.into(), size: [460.0, 300.0], open: None }
    }

    pub fn default_size(mut self, size: [f32; 2]) -> Self {
        self.size = size;
        self
    }

    /// `*open` is set to false when the user closes the window.
    pub fn open(mut self, open: &'a mut bool) -> Self {
        self.open = Some(open);
        self
    }

    /// Show the window; returns true if the user closed it this frame.
    pub fn show(self, ctx: &egui::Context, mut content: impl FnMut(&mut egui::Ui)) -> bool {
        let closed = if ctx.embed_viewports() {
            let mut open = true;
            egui::Window::new(&self.title).open(&mut open).default_size(self.size).show(ctx, |ui| content(ui));
            !open
        } else {
            let id = egui::ViewportId::from_hash_of(("devman-dialog", &self.title));
            let builder = egui::ViewportBuilder::default().with_title(self.title.as_str()).with_inner_size(self.size);
            ctx.show_viewport_immediate(id, builder, |ctx, _class| {
                egui::CentralPanel::default().frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(18))).show(ctx, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| content(ui));
                });
                ctx.input(|i| i.viewport().close_requested())
            })
        };
        if closed {
            if let Some(o) = self.open {
                *o = false;
            }
        }
        closed
    }
}
