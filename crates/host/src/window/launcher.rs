//! Launcher lifetime ends before the guest starts. The window, presenter and
//! configuration survive that transition; no game state is needed for setup.

use super::{ui_log, Screens, Shown, UiAction, UiCursor, BOTTOM, TOP};
use crate::{checked_library, paths, rebuild, Game, Options};
use host_ui::Launcher;
use std::path::PathBuf;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct Job {
    choosing: bool,
    task: JoinHandle<Result<Option<PathBuf>, String>>,
}

pub(super) fn zoom([w, h]: [u32; 2], ppp: f32) -> f32 {
    ((w as f32 / 960.0).min(h as f32 / 550.0) / ppp).max(1.0)
}

fn inspect(options: &Options, page: &mut Launcher) -> Option<ctr_rom::Preview> {
    *page = Launcher::default();
    let layout = paths::Layout::current();
    if options.rom.is_file() || options.rom_given {
        page.path = options.rom.display().to_string();
    }
    let candidates = match layout.library_candidates(options.lib.as_deref()) {
        Ok(candidates) => candidates,
        Err(error) => {
            page.error = Some(error);
            return None;
        }
    };
    if !options.rom.is_file() || !candidates.iter().any(|p| p.is_file()) {
        if let Some(missing) = layout.missing_resources_message() {
            page.error = Some(missing);
        }
        ui_log("launcher: waiting for a game");
        return None;
    }
    // Don't keep a library mapped across recompilation: Windows locks the DLL.
    let check = checked_library(&layout, options.lib.as_deref()).and_then(|_| {
        let title = ctr_rom::Title::load(&options.rom).map_err(|e| e.to_string())?;
        if title.program_id() != title_mirai::TITLE_ID {
            return Err(format!(
                "Expected {:016X}, found {:016X}",
                title_mirai::TITLE_ID,
                title.program_id()
            ));
        }
        Ok(())
    });
    if let Err(error) = check {
        page.error = Some(error);
        return None;
    }
    page.ready = true;
    ui_log("launcher: game ready");
    match ctr_rom::Preview::open(&options.rom) {
        Ok(preview) => {
            page.icon.clone_from(&preview.icon);
            Some(preview)
        }
        Err(error) => {
            eprintln!("launcher: no artwork: {error}");
            None
        }
    }
}

impl Screens {
    pub(crate) fn restore_game_file(&self, options: &mut Options) {
        if !options.rom_given {
            if let Some(path) = &self.config.ui.game_file {
                options.rom.clone_from(path);
            }
        }
    }

    pub(crate) fn launch(&mut self, options: &mut Options) -> Result<Option<Game>, String> {
        let mut job: Option<Job> = None;
        let mut preview = inspect(options, self.launcher.as_mut().unwrap());
        let top = vec![0; TOP.0 * TOP.1 * 4];
        let bottom = vec![0; BOTTOM.0 * BOTTOM.1 * 4];
        loop {
            let start = Instant::now();
            self.pump_events();
            let page = self.launcher.as_mut().unwrap();
            if self.quit {
                // The file dialog cannot start a build by itself. Once compilation
                // has started, reap the child before closing the host.
                if job.as_ref().is_none_or(|task| task.choosing) {
                    return Ok(None);
                }
                page.quitting = true;
                self.ui_open = false;
            }
            if job.as_ref().is_some_and(|task| task.task.is_finished()) {
                let Job { choosing, task } = job.take().unwrap();
                page.busy = false;
                match task
                    .join()
                    .unwrap_or_else(|_| Err("Launcher task failed".into()))
                {
                    Ok(Some(path)) if choosing => {
                        page.path = path.display().to_string();
                        match paths::Layout::current().output(options.lib.as_deref()) {
                            Ok(output) => {
                                page.busy = true;
                                job = Some(Job {
                                    choosing: false,
                                    task: thread::spawn(move || {
                                        rebuild::build(&path, &output)?;
                                        Ok(Some(path))
                                    }),
                                });
                            }
                            Err(error) => {
                                page.error = Some(error);
                            }
                        }
                    }
                    Ok(Some(path)) => {
                        options.rom = path;
                        preview = inspect(options, page);
                        if page.ready {
                            self.config.ui.game_file = Some(options.rom.clone());
                            self.save_config();
                        }
                    }
                    Ok(None) => (),
                    Err(error) => {
                        eprintln!("launcher: {error}");
                        preview = inspect(options, page);
                        page.error = Some(error);
                    }
                }
                if self.quit {
                    return Ok(None);
                }
            }
            if !self.ui_open {
                if let Some(art) = &preview {
                    let window = &self.views[0].window;
                    let (w, h) = window.size_in_pixels();
                    let ppp = w as f32 / window.size().0.max(1) as f32;
                    if let Some(size) = Launcher::preview_size([w, h], ppp * zoom([w, h], ppp)) {
                        let page = self.launcher.as_mut().unwrap();
                        if page.scene_size != size {
                            ui_log(&format!("launcher: preview {size:?}"));
                        }
                        page.scene_size = size;
                        page.scene = art
                            .frame(self.anchor_at.elapsed().as_secs_f32(), size)
                            .unwrap_or_default();
                    }
                }
            }
            self.present(Shown::InMemory(&top), Shown::InMemory(&bottom), None);
            let page = self.launcher.as_mut().unwrap();
            match self.launch_action.take() {
                Some(UiAction::SelectAndRecompile) if job.is_none() => {
                    page.busy = true;
                    page.error = None;
                    job = Some(Job {
                        choosing: true,
                        task: thread::spawn(rebuild::choose),
                    });
                }
                Some(UiAction::StartGame) if page.ready && job.is_none() => {
                    match Game::load(options) {
                        Ok(game) => {
                            ui_log("launcher: entering game");
                            self.launcher = None;
                            self.stop_text_input();
                            self.close_settings();
                            self.apply_cursor(UiCursor::Arrow);
                            self.reconcile_windows();
                            self.last_present = None;
                            self.fps = 0.0;
                            return Ok(Some(game));
                        }
                        Err(error) => {
                            page.ready = false;
                            page.error = Some(error);
                        }
                    }
                }
                _ => (),
            }
            thread::sleep(Duration::from_secs_f64(1.0 / 30.0).saturating_sub(start.elapsed()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_tracks_physical_pixels_and_maximization() {
        let size = |px, dpi| Launcher::preview_size(px, dpi * zoom(px, dpi));
        assert_eq!(size([960, 620], 1.0), Some([800, 480]));
        assert_eq!(size([1920, 1080], 1.0), Some([1600, 960]));
        assert_eq!(size([1920, 1240], 2.0), Some([1600, 960]));
        assert_eq!(size([320, 240], 1.0), None);
    }

    #[test]
    fn missing_library_requires_no_game_or_preview() {
        let mut options = crate::parse_args(std::iter::empty()).unwrap();
        options.lib = Some(PathBuf::from("missing-title-test.dll"));
        let mut page = Launcher {
            ready: true,
            busy: true,
            ..Launcher::default()
        };
        assert!(inspect(&options, &mut page).is_none());
        assert!(!page.ready && !page.busy && page.icon.is_empty());
    }

    #[test]
    #[ignore = "needs a desktop, local ROM and generated library"]
    fn start_reuses_the_launcher_window() {
        let mut options = crate::parse_args(std::iter::empty()).unwrap();
        let dir = std::env::temp_dir().join(format!("mirai-launch-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let mut screens = Screens::open(Some(&dir.join("config.toml")), true).unwrap();
        let id = screens.views[0].id;
        let mut page = Launcher::default();
        inspect(&options, &mut page);
        assert!(page.ready, "{:?}", page.error);
        screens.launch_action = Some(UiAction::StartGame);
        let game = screens.launch(&mut options).unwrap().unwrap();
        assert_eq!(screens.views[0].id, id);
        assert!(!screens.ui_active());
        assert!(!game.code.is_empty());
        screens.request_quit();
        assert!(screens.is_open() && screens.ui_open);
        screens.launch_action = Some(UiAction::ReturnToLauncher);
        assert!(!screens.is_open() && screens.return_to_launcher());
        drop(game);
        drop(screens);
        let mut reopened = Screens::open(Some(&dir.join("config.toml")), true).unwrap();
        assert!(reopened.is_open() && reopened.launcher.is_some());
        reopened.launch_action = Some(UiAction::StartGame);
        assert!(reopened.launch(&mut options).unwrap().is_some());
        drop(reopened);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
