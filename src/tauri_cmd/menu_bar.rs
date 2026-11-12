//! The window's two doors to the menu-bar preference (`crate::menu_bar`):
//! how it stands, and switching it. Thin: the owner decides everything.
//!
//! On a system where bot-hq offers no menu-bar icon the app's slot is empty.
//! Then the preference is said to be not supported, and a switching is
//! refused: nothing is saved for a mode that is not there.

use std::sync::Arc;

use serde::Serialize;
use specta::Type;

use crate::menu_bar::{Slot, View};
use crate::tauri_cmd::error::AppError;

/// How the preference "keep bot-hq in the menu bar" stands.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct MenuBarView {
    /// Whether this system has a menu-bar icon for bot-hq at all.
    pub supported: bool,
    /// `on`, `off` or `unreadable`: what is saved.
    pub wanted: String,
    /// Whether closing the window hides it now. It does only while the icon
    /// is there.
    pub effective: bool,
    /// Why it is not in effect though it is wanted, or why what is saved
    /// could not be read.
    pub trouble: Option<String>,
}

impl From<View> for MenuBarView {
    fn from(view: View) -> Self {
        Self { supported: true, wanted: view.wanted.to_string(), effective: view.effective, trouble: view.trouble }
    }
}

/// How it stands, as the app's slot has it.
pub fn stands(slot: &Slot) -> MenuBarView {
    match slot.get() {
        Some(owner) => owner.view().into(),
        None => MenuBarView { supported: false, wanted: "off".to_string(), effective: false, trouble: None },
    }
}

/// Switch it, through the app's slot.
pub async fn switch(slot: &Slot, on: bool) -> Result<MenuBarView, AppError> {
    let Some(owner) = slot.get() else {
        return Err(AppError::Validation("Keeping bot-hq in the menu bar is not available on this system. Nothing was saved.".to_string()));
    };
    owner.set(on).await.map(MenuBarView::from).map_err(AppError::Internal)
}

/// How the preference "keep bot-hq running in the menu bar when its window
/// is closed" stands.
#[tauri::command]
#[specta::specta]
pub async fn menu_bar_get(slot: tauri::State<'_, Arc<Slot>>) -> Result<MenuBarView, AppError> {
    Ok(stands(&slot))
}

/// Switch that preference on or off. The answer is how it stands
/// afterwards; an error says what could not be done and what was left as it
/// was.
#[tauri::command]
#[specta::specta]
pub async fn menu_bar_set(slot: tauri::State<'_, Arc<Slot>>, on: bool) -> Result<MenuBarView, AppError> {
    switch(&slot, on).await
}

/// The page's answer to an asking to hide its window (`menu-bar:hiding`,
/// with a number): everything that must not go on behind a hidden window is
/// put away. `true`: the window was hidden. `false`: it was not, because the
/// answer came too late, or to an asking that was taken back or replaced.
#[tauri::command]
#[specta::specta]
pub async fn menu_bar_hide_ready(slot: tauri::State<'_, Arc<Slot>>, request: u64) -> Result<bool, AppError> {
    Ok(slot.hide_ready(request).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu_bar::{CloseAction, Switch};
    use futures::future::BoxFuture;
    use std::sync::Mutex;

    /// An owner that notes what it is asked, and answers as it is told to.
    struct Told {
        asked: Mutex<Vec<bool>>,
        /// The askings to hide the window that were answered through the door.
        answered: Mutex<Vec<u64>>,
        refuses: Option<&'static str>,
    }

    impl Switch for Told {
        fn view(&self) -> View {
            View { wanted: "on", effective: false, trouble: Some("its icon could not be made".to_string()) }
        }

        fn set(&self, on: bool) -> BoxFuture<'_, Result<View, String>> {
            self.asked.lock().unwrap().push(on);
            let said = match self.refuses {
                Some(why) => Err(why.to_string()),
                None => Ok(View { wanted: if on { "on" } else { "off" }, effective: on, trouble: None }),
            };
            Box::pin(async move { said })
        }

        fn close_requested(&self, _window: &str) -> CloseAction {
            CloseAction::LetClose
        }

        fn exiting(&self) {}

        fn hiding(&self) -> u64 {
            0
        }

        fn cancel_hiding(&self) {}

        fn hide_ready(&self, request: u64) -> BoxFuture<'_, bool> {
            self.answered.lock().unwrap().push(request);
            let hidden = self.refuses.is_none();
            Box::pin(async move { hidden })
        }
    }

    /// With no owner in the app's slot the preference is not supported, and
    /// a switching either way is refused: nothing is saved for a mode that
    /// is not there.
    #[tokio::test]
    async fn a_system_without_the_icon_says_so_and_takes_no_switching() {
        let slot = Slot::default();
        assert_eq!(stands(&slot), MenuBarView { supported: false, wanted: "off".into(), effective: false, trouble: None });
        for on in [true, false] {
            match switch(&slot, on).await {
                Err(AppError::Validation(why)) => assert!(why.contains("not available on this system") && why.contains("Nothing was saved"), "{why}"),
                other => panic!("{on}: {other:?}"),
            }
        }
    }

    /// With an owner, the doors say what the owner says: how it stands, its
    /// answer to a switching, and its refusal in its own words.
    #[tokio::test]
    async fn the_doors_pass_on_what_the_owner_says() {
        let slot = Slot::default();
        let owner = Arc::new(Told { asked: Mutex::default(), answered: Mutex::default(), refuses: None });
        assert!(slot.fill(owner.clone()));
        assert_eq!(stands(&slot), MenuBarView { supported: true, wanted: "on".into(), effective: false, trouble: Some("its icon could not be made".into()) });
        assert_eq!(switch(&slot, true).await.unwrap(), MenuBarView { supported: true, wanted: "on".into(), effective: true, trouble: None });
        assert_eq!(switch(&slot, false).await.unwrap(), MenuBarView { supported: true, wanted: "off".into(), effective: false, trouble: None });
        assert_eq!(*owner.asked.lock().unwrap(), [true, false]);
        // The page's answer to an asking to hide the window reaches the owner, with its number.
        assert!(slot.hide_ready(7).await);
        assert_eq!(*owner.answered.lock().unwrap(), [7]);

        let slot = Slot::default();
        assert!(slot.fill(Arc::new(Told { asked: Mutex::default(), answered: Mutex::default(), refuses: Some("The window could not be shown, so the menu bar's icon stays") })));
        match switch(&slot, false).await {
            Err(AppError::Internal(why)) => assert_eq!(why, "The window could not be shown, so the menu bar's icon stays"),
            other => panic!("{other:?}"),
        }
    }
}
