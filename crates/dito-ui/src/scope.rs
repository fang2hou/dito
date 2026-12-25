use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gpui_kit::*;

use super::copy_button::CopyRun;
use super::plate::PlateMotion;

static NEXT_SCOPE_ID: AtomicU64 = AtomicU64::new(1);

/// Fresh for every [`MotionScope::new`] and [`MotionScope::reset`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MotionScopeId(u64);

impl MotionScopeId {
    fn next() -> Self {
        Self(NEXT_SCOPE_ID.fetch_add(1, Ordering::Relaxed))
    }
}

/// Lives and dies with its owner; ids are unique only inside one registry.
pub(super) struct Registry {
    /// Per animated value: (from, to, start, key).
    pub(super) tweens: HashMap<ElementId, (f32, f32, Instant, usize)>,
    pub(super) hovered: HashMap<ElementId, bool>,
    /// The build that last drew each hover-tracked element. A control that a build no longer draws (a closed
    /// dialog, a hidden button) never hears the pointer leave, so its hover is forgotten after that build.
    pub(super) hover_seen: HashMap<ElementId, u64>,
    pub(super) build: u64,
    pub(super) plates: HashMap<ElementId, PlateMotion>,
    /// The latest confirmation of each copy button.
    pub(super) copies: HashMap<ElementId, CopyRun>,
    /// Last value and number of flips seen per element id; a flip starts a new animation keyed by the count.
    pub(super) flips: HashMap<ElementId, (bool, usize, Instant)>,
    /// Captured at build time for the tooltip.
    pub(super) tips: HashMap<ElementId, SharedString>,
    pub(super) tip_epoch: u64,
    /// Width of the last painted fill-width select button, read by its menu panel. The panel is built before the
    /// button paints, so it sees the previous frame's measurement, which stays correct because the button repaints
    /// every frame.
    pub(super) select_w: HashMap<&'static str, f32>,
    /// Select buttons that were pressed while their menu was open (the outside-click already closed it).
    pub(super) pressed_open: HashSet<ElementId>,
    /// The view that draws every control of this scope, when it has named itself with [`ScopeHandle::owned_by`].
    pub(super) owner: Option<EntityId>,
    pub(super) id: MotionScopeId,
}

impl Registry {
    fn fresh() -> Self {
        Self {
            tweens: HashMap::new(),
            hovered: HashMap::new(),
            hover_seen: HashMap::new(),
            build: 0,
            plates: HashMap::new(),
            copies: HashMap::new(),
            flips: HashMap::new(),
            tips: HashMap::new(),
            tip_epoch: 0,
            select_w: HashMap::new(),
            pressed_open: HashSet::new(),
            owner: None,
            id: MotionScopeId::next(),
        }
    }
}

/// [`reset`](Self::reset) swaps in a fresh registry, so every handle handed out before dies: a control drawn again
/// later never replays a remembered value, and a late callback from the old generation can neither read nor
/// reinsert state.
pub struct MotionScope {
    registry: Rc<RefCell<Registry>>,
}

impl MotionScope {
    pub fn new() -> Self {
        Self { registry: Rc::new(RefCell::new(Registry::fresh())) }
    }

    /// Elements that follow start un-hovered and at their targets; GPUI then reports the real pointer state on the
    /// first frame, so a pointer already over a control lights it up again.
    pub fn reset(&mut self) {
        self.registry = Rc::new(RefCell::new(Registry::fresh()));
    }

    /// For closures that run after the build (hover events, paint, animation frames). It never keeps the registry
    /// alive.
    pub fn handle(&self) -> ScopeHandle {
        ScopeHandle { registry: Rc::downgrade(&self.registry) }
    }

    /// Tests only; production reads it via `Debug`.
    #[cfg(test)]
    pub fn id(&self) -> MotionScopeId {
        self.registry.borrow().id
    }
}

impl Default for MotionScope {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MotionScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // try_borrow: formatting must never panic on an already-borrowed registry.
        let id = self.registry.try_borrow().ok().map(|reg| reg.id);
        f.debug_struct("MotionScope").field("id", &id).finish_non_exhaustive()
    }
}

/// Safe to capture in closures that outlive the build; once the owner resets or drops the scope, the handle is
/// [`expired`](Self::expired) and every access through it yields the static default.
#[derive(Clone)]
pub struct ScopeHandle {
    registry: Weak<RefCell<Registry>>,
}

impl ScopeHandle {
    fn detached() -> Self {
        Self { registry: Weak::new() }
    }

    pub fn expired(&self) -> bool {
        self.registry.strong_count() == 0
    }

    pub(super) fn registry(&self) -> Option<Rc<RefCell<Registry>>> {
        self.registry.upgrade()
    }

    /// Names the view that draws every control of this scope. A hover change under it then notifies that view
    /// instead of refreshing the window, so a view the window embeds as cached is reused, not built again.
    pub fn owned_by(self, owner: EntityId) -> Self {
        if let Some(reg) = self.registry() {
            reg.borrow_mut().owner = Some(owner);
        }
        self
    }
}

impl std::fmt::Debug for ScopeHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // try_borrow: formatting must never panic on an already-borrowed registry.
        let id = self.registry.upgrade().and_then(|reg| reg.try_borrow().ok().map(|reg| reg.id));
        f.debug_struct("ScopeHandle").field("id", &id).field("expired", &self.expired()).finish_non_exhaustive()
    }
}

thread_local! {
    /// The scope the currently building elements belong to. Set by [`with_motion_scope`] for the
    /// duration of a render (or one page of it); callbacks capture it at build time instead.
    static AMBIENT: RefCell<ScopeHandle> = RefCell::new(ScopeHandle::detached());
}

/// Detached (never live) outside a [`with_motion_scope`] region: reads then take their static defaults.
pub fn motion_scope() -> ScopeHandle {
    AMBIENT.with(|s| s.borrow().clone())
}

/// Restores the previous ambient scope when `f` returns or unwinds, so nesting and early exits keep the parent's
/// scope.
pub fn with_motion_scope<R>(scope: ScopeHandle, f: impl FnOnce() -> R) -> R {
    struct Restore {
        prev: ScopeHandle,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            AMBIENT.with(|cell| *cell.borrow_mut() = self.prev.clone());
        }
    }
    let prev = AMBIENT.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), scope));
    let _guard = Restore { prev };
    f()
}

/// A view's full build under its scope. Hover remembered for controls this build did not draw is dropped, so a
/// control that comes back (a reopened dialog, a reshown button) starts un-hovered and GPUI reports the real pointer.
/// Use it for the top-level render of a view; nested regions keep [`with_motion_scope`].
pub fn render_with_scope<R>(scope: ScopeHandle, f: impl FnOnce() -> R) -> R {
    let registry = scope.registry();
    if let Some(reg) = &registry {
        reg.borrow_mut().build += 1;
    }
    let out = with_motion_scope(scope, f);
    if let Some(reg) = registry {
        let mut reg = reg.borrow_mut();
        let build = reg.build;
        let stale: Vec<ElementId> =
            reg.hovered.keys().filter(|id| reg.hover_seen.get(*id) != Some(&build)).cloned().collect();
        for id in stale {
            reg.hovered.remove(&id);
            reg.tweens.remove(&ElementId::from((id, "hover-fill")));
        }
        reg.hover_seen.retain(|_, seen| *seen == build);
    }
    out
}

/// [`with_motion_scope`] for what a virtual list draws once the build under [`render_with_scope`] has returned. It
/// counts as drawn by the next build, which ends before the list draws it again and would forget its hover otherwise.
pub fn with_motion_scope_after_build<R>(scope: ScopeHandle, f: impl FnOnce() -> R) -> R {
    let registry = scope.registry();
    if let Some(reg) = &registry {
        reg.borrow_mut().build += 1;
    }
    let out = with_motion_scope(scope, f);
    if let Some(reg) = registry {
        reg.borrow_mut().build -= 1;
    }
    out
}

pub(super) fn ambient_registry() -> Option<Rc<RefCell<Registry>>> {
    motion_scope().registry()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{ElementId, MotionScope, PlateMotion, ScopeHandle, SharedString, motion_scope, with_motion_scope};
    use crate::hover::{is_hovered, is_hovered_in, reset_hover};
    use crate::plate::plate_state;
    use crate::tween::{count_flips, tween_to_at};

    #[test]
    fn a_control_a_build_stops_drawing_comes_back_unhovered() {
        let scope = MotionScope::new();
        let id = ElementId::from("dialog-close");
        super::render_with_scope(scope.handle(), || {
            let track = crate::hover::hover_tracker(id.clone());
            drop(track);
        });
        scope.handle().registry().unwrap().borrow_mut().hovered.insert(id.clone(), true);
        assert!(is_hovered_in(&scope.handle(), &id), "hovered while drawn");
        super::render_with_scope(scope.handle(), || {});
        assert!(!is_hovered_in(&scope.handle(), &id), "a build without the control forgets its hover");
    }

    #[test]
    fn a_row_drawn_after_its_build_keeps_its_hover_until_a_list_leaves_it_out() {
        let scope = MotionScope::new();
        let id = ElementId::from("row-button");
        let build = || super::render_with_scope(scope.handle(), || {});
        let draw_row = || {
            super::with_motion_scope_after_build(scope.handle(), || drop(crate::hover::hover_tracker(id.clone())));
        };
        build();
        draw_row();
        scope.handle().registry().unwrap().borrow_mut().hovered.insert(id.clone(), true);
        for _ in 0..3 {
            build();
            assert!(is_hovered_in(&scope.handle(), &id), "the build ends before the list draws the row again");
            draw_row();
        }
        build();
        build();
        assert!(!is_hovered_in(&scope.handle(), &id), "the list no longer draws the row");
    }

    #[test]
    fn two_live_scopes_isolate_the_same_id_in_every_registry() {
        let (a, b) = (MotionScope::new(), MotionScope::new());
        let id = ElementId::from("shared-id");
        let (ra, rb) = (a.handle().registry().unwrap(), b.handle().registry().unwrap());
        ra.borrow_mut().hovered.insert(id.clone(), true);
        ra.borrow_mut().tweens.insert(id.clone(), (0., 1., Instant::now(), 3));
        let mut plate = PlateMotion::settled((0., 1.));
        plate.retarget((2., 3.));
        ra.borrow_mut().plates.insert(id.clone(), plate);
        ra.borrow_mut().flips.insert(id.clone(), (true, 2, Instant::now()));
        ra.borrow_mut().tips.insert(id.clone(), SharedString::from("tip"));
        ra.borrow_mut().select_w.insert("sel", 240.);
        ra.borrow_mut().pressed_open.insert(id.clone());
        let (ra, rb) = (ra.borrow(), rb.borrow());
        assert!(is_hovered_in(&a.handle(), &id) && !is_hovered_in(&b.handle(), &id), "hover");
        assert_eq!(ra.tweens.get(&id).unwrap().3, 3, "tween key");
        assert!(!rb.tweens.contains_key(&id));
        assert_eq!(ra.plates.get(&id).unwrap().key, 1, "plate generation");
        assert!(!rb.plates.contains_key(&id));
        assert_eq!(ra.flips.get(&id).unwrap().1, 2, "flip count");
        assert!(!rb.flips.contains_key(&id));
        assert_eq!(ra.tips.get(&id).map(|s| &**s), Some("tip"));
        assert!(!rb.tips.contains_key(&id));
        assert_eq!(ra.select_w.get("sel"), Some(&240.));
        assert_eq!(rb.select_w.get("sel"), None);
        assert!(ra.pressed_open.contains(&id) && !rb.pressed_open.contains(&id));
    }

    #[test]
    fn resetting_or_dropping_an_owner_expires_its_old_handles() {
        let mut scope = MotionScope::new();
        let old = scope.handle();
        let old_id = scope.id();
        assert!(!old.expired());
        scope.reset();
        assert!(old.expired(), "a reset kills the handles of the previous generation");
        assert_ne!(scope.id(), old_id, "a reset allocates a fresh id");
        let current = scope.handle();
        drop(scope);
        assert!(current.expired(), "dropping the owner expires its handles");
    }

    #[test]
    fn late_callbacks_from_an_expired_scope_neither_read_nor_reinsert_state() {
        let mut scope = MotionScope::new();
        let late = scope.handle();
        scope.reset();
        let fresh = scope.handle();
        let id = ElementId::from("late");
        assert_eq!(tween_to_at(&late, &id, 7., Duration::from_millis(100)), (7., 7., false, 0));
        with_motion_scope(late.clone(), || {
            assert!(!is_hovered(&id));
            assert_eq!(count_flips(&id, true, Duration::from_millis(100)), 0, "no flip to replay");
        });
        assert!(!(late.registry().is_some()), "the expired handle upgrades to nothing, so it cannot reinsert entries");
        assert!(fresh.registry().unwrap().borrow().tweens.is_empty(), "the new generation stays clean");
    }

    #[test]
    fn a_thousand_navigation_renewals_release_every_retired_registry() {
        let mut scope = MotionScope::new();
        let mut retired = Vec::with_capacity(1000);
        for _ in 0..1000 {
            retired.push(scope.handle());
            scope.reset();
        }
        assert!(retired.iter().all(|h| h.expired()), "every retired generation was released");
        assert!(!scope.handle().expired());
    }

    #[test]
    fn shell_and_leaving_scopes_survive_while_a_page_scope_renews() {
        let (shell, leaving, mut page) = (MotionScope::new(), MotionScope::new(), MotionScope::new());
        let nav = ElementId::from("nav");
        let out = ElementId::from("out");
        shell.handle().registry().unwrap().borrow_mut().hovered.insert(nav.clone(), true);
        leaving.handle().registry().unwrap().borrow_mut().tweens.insert(out.clone(), (0., 1., Instant::now(), 1));
        page.reset();
        assert!(is_hovered_in(&shell.handle(), &nav), "the shell keeps its plate and hover");
        assert!(
            leaving.handle().registry().unwrap().borrow().tweens.contains_key(&out),
            "the leaving step keeps its state until the transition ends"
        );
        assert!(!is_hovered_in(&page.handle(), &nav));
    }

    #[test]
    fn the_ambient_guard_restores_the_parent_scope_on_nesting() {
        let (outer, inner) = (MotionScope::new(), MotionScope::new());
        let probe = ElementId::from("probe");
        // Conflicting values for one id: only a correct restore can tell the scopes apart.
        outer.handle().registry().unwrap().borrow_mut().hovered.insert(probe.clone(), true);
        inner.handle().registry().unwrap().borrow_mut().hovered.insert(probe.clone(), false);
        with_motion_scope(outer.handle(), || {
            assert!(is_hovered(&probe), "the outer scope is ambient first");
            with_motion_scope(inner.handle(), || {
                assert!(!is_hovered(&probe), "the inner scope is ambient while it runs");
            });
            assert!(is_hovered(&probe), "the outer scope is restored after the inner returns");
        });
        assert!(!is_hovered(&probe), "after the outer returns the ambient scope is detached");
    }

    #[test]
    fn an_expired_ambient_scope_yields_static_defaults() {
        let detached = ScopeHandle::detached();
        with_motion_scope(detached, || {
            let id = ElementId::from("detached");
            assert!(!is_hovered(&id));
            assert_eq!(count_flips(&id, true, Duration::from_millis(100)), 0);
            let plate = plate_state(id.clone(), (10., 50.));
            assert!(!plate.active, "a plate with no scope rests at its target");
            assert_eq!(tween_to_at(&motion_scope(), &id, 3., Duration::from_millis(100)), (3., 3., false, 0));
            reset_hover(&id);
        });
    }

    #[test]
    fn a_deferred_build_restores_the_scope_it_was_built_under() {
        // Deferred work (RenderOnce elements, paint closures) runs after the building page's
        // guard has ended; without restoring the captured handle it would see no scope at all.
        let scope = MotionScope::new();
        let handle = scope.handle();
        let id = ElementId::from("deferred");
        with_motion_scope(handle.clone(), || {
            handle.registry().unwrap().borrow_mut().hovered.insert(id.clone(), true);
            assert!(is_hovered(&id), "inside the build the ambient scope is live");
        });
        assert!(!is_hovered(&id), "after the guard ends the ambient scope is detached");
        let deferred = with_motion_scope(handle, || is_hovered(&id));
        assert!(deferred, "restoring the captured handle reads the owner's registry");
    }

    #[test]
    fn invalidating_every_owner_scope_on_close_expires_all_handles() {
        let mut shell = MotionScope::new();
        let mut pages: Vec<MotionScope> = (0..7).map(|_| MotionScope::new()).collect();
        let handles: Vec<ScopeHandle> =
            std::iter::once(shell.handle()).chain(pages.iter().map(MotionScope::handle)).collect();
        shell.reset();
        for page in &mut pages {
            page.reset();
        }
        assert!(handles.iter().all(ScopeHandle::expired), "a close invalidates shell and pages alike");
    }
}
