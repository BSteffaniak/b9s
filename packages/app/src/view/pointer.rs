// Copied from bdag (packages/app/src/view/pointer.rs); keep in sync until the shared shell is extracted.
//! Pointer feedback: clickable rectangles get a hand pointer (OSC 22) where
//! the terminal supports it, registered next to their click routing so the
//! two cannot drift apart.

use bmux_tui::geometry::Rect;
use bmux_tui::hit::{HitRegion, HitRole};
use bmux_tui::paint::PaintCx;

/// Mark `rect` as a button or link.
pub fn action(cx: &mut PaintCx<'_, '_>, rect: Rect) {
    if rect.width > 0 && rect.height > 0 {
        cx.push_hit(
            HitRegion::new(format!("b9s.{}.{}", rect.x, rect.y), rect).role(HitRole::Action),
        );
    }
}

/// Cover what was painted so far, so a modal's backdrop shows the default
/// pointer instead of the controls beneath it.
pub fn backdrop(cx: &mut PaintCx<'_, '_>, area: Rect) {
    cx.push_hit(HitRegion::new("b9s.backdrop", area).role(HitRole::Background));
}
