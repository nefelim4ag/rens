//! The icon in the menu bar of macOS. GPUI has no API for it, so this file calls `AppKit`.
#![allow(unsafe_code)]

use std::cell::RefCell;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::App;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{AllocAnyThread as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{NSData, NSSize, NSString, ns_string};

use crate::commands::{About, Quit};

const OPEN: isize = 1;
const ABOUT: isize = 2;
const QUIT: isize = 3;

define_class!(
    /// Gets the clicks on the menu.
    // SAFETY: NSObject has no rules for its subclasses, and this one has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = UnboundedSender<isize>]
    struct Target;

    impl Target {
        // SAFETY: AppKit calls an action with its sender, and only menu items have this one.
        #[unsafe(method(chosen:))]
        fn chosen(&self, item: &NSMenuItem) {
            // The app reads this after AppKit has closed the menu. When the app quits, nobody reads it.
            _ = self.ivars().unbounded_send(item.tag());
        }
    }
);

struct Tray {
    item: Retained<NSStatusItem>,
    /// The menu items do not keep their target.
    _target: Retained<Target>,
}

impl Drop for Tray {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Shows or removes the icon.
pub fn show(on: bool, cx: &mut App) {
    TRAY.with_borrow_mut(|tray| {
        if on != tray.is_some() {
            *tray = if on { MainThreadMarker::new().map(|main| make(main, cx)) } else { None };
        }
    });
}

fn make(main: MainThreadMarker, cx: &mut App) -> Tray {
    let (send, mut chosen) = unbounded();
    // Ends when the icon goes away.
    cx.spawn(async move |cx| {
        while let Some(tag) = chosen.next().await {
            cx.update(|cx| match tag {
                QUIT => cx.dispatch_action(&Quit),
                _ => {
                    cx.activate(true);
                    if cx.windows().is_empty() {
                        crate::open_main(cx);
                    }
                    if tag == ABOUT {
                        cx.dispatch_action(&About);
                    }
                }
            });
        }
    })
    .detach();
    // SAFETY: this is the plain start of an NSObject.
    let target: Retained<Target> = unsafe { msg_send![super(Target::alloc(main).set_ivars(send)), init] };
    let menu = NSMenu::new(main);
    for (title, tag) in [(ns_string!("Open Rens"), OPEN), (ns_string!("About Rens"), ABOUT), (ns_string!("Quit App"), QUIT)] {
        if tag == QUIT {
            menu.addItem(&NSMenuItem::separatorItem(main));
        }
        // SAFETY: `Target` has the method `chosen:`, and it lives as long as the menu.
        let item = unsafe {
            let item = NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(main), title, Some(sel!(chosen:)), &NSString::new());
            let object: &AnyObject = &target;
            item.setTarget(Some(object));
            item
        };
        item.setTag(tag);
        menu.addItem(&item);
    }
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(include_bytes!("../../../assets/app/tray.png")));
    if let (Some(button), Some(image)) = (item.button(main), image) {
        image.setSize(NSSize::new(18., 18.));
        // The system gives a template the colour of the menu bar.
        image.setTemplate(true);
        button.setImage(Some(&image));
        button.setToolTip(Some(ns_string!("Rens")));
    }
    item.setMenu(Some(&menu));
    Tray { item, _target: target }
}
