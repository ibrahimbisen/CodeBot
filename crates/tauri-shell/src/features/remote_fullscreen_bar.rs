use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct BarItem {
    pub id: String,
    pub label: String,
    pub symbol: String,
    pub icon_only: bool,
    pub selected: bool,
    pub enabled: bool,
}

#[cfg(any(target_os = "macos", test))]
pub fn covered_height(content_top: f64, strip_bottom: f64) -> f64 {
    (content_top - strip_bottom).clamp(0.0, 200.0).round()
}

#[cfg(target_os = "macos")]
pub use native::{covered, remove, show, sync};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod native {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSBezelStyle, NSButton, NSButtonType, NSCellImagePosition, NSControlStateValueOff, NSControlStateValueOn,
        NSImage, NSLayoutAttribute, NSStackView, NSTitlebarAccessoryViewController, NSView, NSWindow, NSWindowButton,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSEdgeInsets, NSObject, NSPoint, NSRect, NSSize, NSString};

    use super::{BarItem, covered_height};

    struct Press {
        ids: Vec<String>,
        run: Box<dyn Fn(&str)>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "CodebotRemoteBarTarget"]
        #[ivars = Press]
        struct Target;

        impl Target {
            #[unsafe(method(codebotRemoteBarItem:))]
            fn item(&self, sender: &NSButton) {
                let press = self.ivars();
                if let Some(id) = usize::try_from(sender.tag()).ok().and_then(|index| press.ids.get(index)) {
                    (press.run)(id);
                }
            }
        }
    );

    struct Bar {
        controller: Retained<NSTitlebarAccessoryViewController>,
        window: Retained<NSWindow>,
        _target: Retained<Target>,
    }

    thread_local! {
        static BARS: RefCell<HashMap<String, Bar>> = RefCell::new(HashMap::new());
    }

    fn button(item: &BarItem, tag: usize, target: &Target, mtm: MainThreadMarker) -> Retained<NSButton> {
        let target: &AnyObject = target;
        let action = sel!(codebotRemoteBarItem:);
        let label = NSString::from_str(&item.label);
        let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(&item.symbol),
            Some(&label),
        );
        let button = match image {
            Some(image) if item.icon_only => unsafe {
                NSButton::buttonWithImage_target_action(&image, Some(target), Some(action), mtm)
            },
            Some(image) if !item.symbol.is_empty() => unsafe {
                let button =
                    NSButton::buttonWithTitle_image_target_action(&label, &image, Some(target), Some(action), mtm);
                button.setImagePosition(NSCellImagePosition::ImageLeading);
                button
            },
            _ => unsafe { NSButton::buttonWithTitle_target_action(&label, Some(target), Some(action), mtm) },
        };
        button.setBezelStyle(NSBezelStyle::AccessoryBarAction);
        if item.selected {
            button.setButtonType(NSButtonType::PushOnPushOff);
            button.setState(NSControlStateValueOn);
        } else {
            button.setShowsBorderOnlyWhileMouseInside(true);
            button.setState(NSControlStateValueOff);
        }
        button.setToolTip(Some(&label));
        button.setEnabled(item.enabled);
        button.setRefusesFirstResponder(true);
        button.setTag(isize::try_from(tag).unwrap_or(-1));
        button
    }

    fn detach(bar: &Bar) {
        let controllers = bar.window.titlebarAccessoryViewControllers();
        let index = controllers.iter().position(|controller| *controller == *bar.controller);
        if let Some(index) = index.and_then(|index| isize::try_from(index).ok()) {
            bar.window.removeTitlebarAccessoryViewControllerAtIndex(index);
        }
    }

    pub fn show(label: &str, window: &NSWindow, items: &[BarItem], run: Box<dyn Fn(&str)>) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        remove(label);
        let press = Press { ids: items.iter().map(|item| item.id.clone()).collect(), run };
        let target = Target::alloc(mtm).set_ivars(press);
        let target: Retained<Target> = unsafe { msg_send![super(target), init] };

        let row = NSStackView::new(mtm);
        row.setSpacing(4.0);
        row.setEdgeInsets(NSEdgeInsets { top: 0.0, left: 0.0, bottom: 0.0, right: 8.0 });
        for (tag, item) in items.iter().enumerate() {
            let view: Retained<NSButton> = button(item, tag, &target, mtm);
            row.addArrangedSubview(&view);
        }
        let size = row.fittingSize();
        row.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(size.width, size.height)));

        let controller = NSTitlebarAccessoryViewController::new(mtm);
        let view: &NSView = &row;
        controller.setView(view);
        controller.setLayoutAttribute(NSLayoutAttribute::Right);
        window.addTitlebarAccessoryViewController(&controller);
        let window: Retained<NSWindow> = window.into();
        sync_controller(&controller, &window);
        BARS.with(|bars| bars.borrow_mut().insert(label.to_owned(), Bar { controller, window, _target: target }));
    }

    pub fn remove(label: &str) {
        if let Some(bar) = BARS.with(|bars| bars.borrow_mut().remove(label)) {
            detach(&bar);
        }
    }

    fn fullscreen(window: &NSWindow) -> bool {
        window.styleMask().contains(NSWindowStyleMask::FullScreen)
    }

    fn sync_controller(controller: &NSTitlebarAccessoryViewController, window: &NSWindow) {
        let hidden = !fullscreen(window);
        if controller.isHidden() != hidden {
            controller.setHidden(hidden);
        }
    }

    pub fn sync(label: &str, window: &NSWindow) -> f64 {
        BARS.with(|bars| {
            if let Some(bar) = bars.borrow().get(label) {
                sync_controller(&bar.controller, window);
            }
        });
        covered(window)
    }

    pub fn covered(window: &NSWindow) -> f64 {
        if !fullscreen(window) {
            return 0.0;
        }
        let Some(close) = window.standardWindowButton(NSWindowButton::CloseButton) else {
            return 0.0;
        };
        let Some(strip) = (unsafe { close.superview() }) else {
            return 0.0;
        };
        let (Some(host), Some(content)) = (strip.window(), window.contentView()) else {
            return 0.0;
        };
        if !host.isVisible() || host.alphaValue() < 0.01 || strip.isHiddenOrHasHiddenAncestor() {
            return 0.0;
        }
        let strip = host.convertRectToScreen(strip.convertRect_toView(strip.bounds(), None));
        let content = window.convertRectToScreen(content.convertRect_toView(content.bounds(), None));
        covered_height(content.origin.y + content.size.height, strip.origin.y)
    }
}

#[cfg(test)]
mod tests {
    use super::covered_height;

    #[test]
    fn the_covered_height_follows_the_system_title_strip() {
        let top = 1440.0;
        assert_eq!(covered_height(top, top - 62.0), 62.0, "menu bar and title bar over the window");
        assert_eq!(covered_height(top, top - 32.0), 32.0, "window under the notch or under a fixed menu bar");
        assert_eq!(covered_height(top, top - 17.4), 17.0, "during the slide");
        assert_eq!(covered_height(top, top), 0.0, "just out of the window");
        assert_eq!(covered_height(top, top + 32.0), 0.0, "parked above the window");
        assert_eq!(covered_height(top, -5000.0), 200.0);
    }
}
