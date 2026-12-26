use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, Bounds, ContentMask, Context, Element, ElementId,
    ElementScale, Entity, EntityId, GlobalElementId, InspectorElementId, IntoElement, IsZero,
    LayoutId, PaintIndex, Pixels, Point, PrepaintStateIndex, Render, RenderOnce, Style,
    StyleRefinement, TextStyle, WeakEntity,
};
use crate::{Empty, Window};
use anyhow::Result;
use collections::FxHashSet;
use refineable::Refineable;
use std::mem;
use std::{any::TypeId, fmt, ops::Range};

/// A dynamically-typed view handle that can be downcast to a specific `Entity<V>`.
///
/// This is the type-erased counterpart to [`ViewElement`]: it holds an entity plus
/// a function pointer to its render, and is itself a [`View`], so embedding it as an
/// element goes through the same [`ViewElement`] machinery as any other view.
#[derive(Clone, Debug)]
pub struct AnyView {
    entity: AnyEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(value: Entity<V>) -> Self {
        AnyView {
            entity: value.into_any(),
            render: any_view::render::<V>,
        }
    }
}

impl AnyView {
    /// Embed this view as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is recycled from the previous frame unless
    /// [Context::notify] was called on the backing entity since it was rendered
    /// (or [Window::refresh] is called, which ignores caching).
    pub fn cached(self, style: StyleRefinement) -> ViewElement<AnyView> {
        ViewElement::new(self).cached(style)
    }

    /// Convert this to a weak handle.
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render: self.render,
        }
    }

    /// Convert this to a [Entity] of a specific type.
    /// If this handle does not contain a view of the specified type, returns itself in an `Err` variant.
    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        match self.entity.downcast() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render: self.render,
            }),
        }
    }

    /// Gets the [TypeId] of the underlying view.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type
    }

    /// The [`EntityId`] of this view.
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

/// `AnyView` is the type-erased [`View`]: its `render` is a function pointer rather
/// than a concrete type, but it participates in the reactive graph exactly like any
/// other view via [`ViewElement`].
impl View for AnyView {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.entity.entity_id())
    }

    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        (self.render)(&self, window, cx)
    }
}

impl<V: 'static + Render> IntoElement for Entity<V> {
    type Element = ViewElement<Entity<V>>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

impl IntoElement for AnyView {
    type Element = ViewElement<AnyView>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

/// A weak, dynamically-typed view handle.
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
}

impl AnyWeakView {
    /// Upgrade to a strong `AnyView` handle, if the view is still alive.
    pub fn upgrade(&self) -> Option<AnyView> {
        let entity = self.entity.upgrade()?;
        Some(AnyView {
            entity,
            render: self.render,
        })
    }
}

impl<V: 'static + Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(view: WeakEntity<V>) -> Self {
        AnyWeakView {
            entity: view.into(),
            render: any_view::render::<V>,
        }
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl std::fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity_id", &self.entity.entity_id)
            .finish_non_exhaustive()
    }
}

mod any_view {
    use crate::{AnyElement, AnyView, App, IntoElement, Render, Window};

    pub(crate) fn render<V: 'static + Render>(
        view: &AnyView,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let view = view.clone().downcast::<V>().unwrap();
        // Record the view's Render type name so the accessibility debug dump can
        // attribute nodes to the view that produced them.
        #[cfg(debug_assertions)]
        window
            .a11y
            .view_type_names
            .insert(view.entity_id(), std::any::type_name::<V>());
        view.update(cx, |view, cx| view.render(window, cx).into_any_element())
    }
}

/// A renderable that participates in GPUI's reactive graph — the unifying model
/// behind [`Render`] and [`RenderOnce`].
///
/// When `entity_id()` returns `Some`, that id becomes the view's identity: it gets
/// a unique element-id space (so internal `use_state` / `.id(..)` never collide
/// across siblings) and `cx.notify()` on that entity re-renders only this view's
/// subtree. `None` behaves like a stateless component.
///
/// You rarely implement `View` directly. `Entity<T: Render>` and any `T: RenderOnce`
/// get a blanket impl below; implement it by hand only when a component needs both
/// parent-supplied props *and* a backing entity for identity.
pub trait View: 'static + Sized {
    /// This view's identity, if it has one. A view typically holds the backing
    /// entity as a field and returns its [`EntityId`] here.
    ///
    /// The id becomes this view's [`ElementId`], so two views keyed on the same
    /// entity must not be rendered at the same position in the element tree
    /// (e.g. as siblings under the same parent): their internal element state
    /// (`use_state`, scroll offsets, etc.) would silently collide. Nesting is
    /// fine — the id is scoped by the parent path.
    fn entity_id(&self) -> Option<EntityId>;

    /// Render this view into an element tree, consuming `self`.
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// A stateless component (`RenderOnce`) is a `View` with no identity.
impl<T: RenderOnce> View for T {
    fn entity_id(&self) -> Option<EntityId> {
        None
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self, window, cx)
    }
}

/// An entity that renders itself (`Render`) is a `View` keyed on its own id.
impl<T: Render> View for Entity<T> {
    fn entity_id(&self) -> Option<EntityId> {
        Some(Entity::entity_id(self))
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.update(cx, |this, cx| {
            Render::render(this, window, cx).into_any_element()
        })
    }
}

impl<T: Render> Entity<T> {
    /// Embed this entity as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is reused until the entity is notified (or the
    /// cached bounds / text style change). Caching requires a definite size:
    /// a cached view is laid out from `style` and is *not* measured from its
    /// contents. Use [`ViewElement::new`] (or `.child(entity)`) for the
    /// uncached case.
    #[track_caller]
    pub fn cached(self, style: StyleRefinement) -> ViewElement<Entity<T>> {
        ViewElement::new(self).cached(style)
    }
}

/// Reason a cached [`ViewElement`] missed its cache and re-rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewCacheMissReason {
    /// First time this view element was prepainted (no prior state).
    New,
    /// The view entity was marked dirty.
    Dirty,
    /// Layout bounds changed.
    Bounds,
    /// Content mask changed.
    ContentMask,
    /// Inherited text style changed.
    TextStyle,
    /// Element scale changed.
    Scale,
    /// Element opacity changed (legacy variant; opacity is modulated dynamically by `Scene`).
    Opacity,
    /// Root rem size changed.
    RemSize,
    /// Window-wide refresh was active.
    Refresh,
    /// Accessibility or inspector picking disabled caching.
    A11y,
}

/// Request layout state for [`ViewElement`], distinguishing uncached and cached-leaf
/// paths so `prepaint` and `paint` handle `ViewElementState` consistently.
#[doc(hidden)]
pub enum ViewRequestLayoutState {
    Uncached(Option<AnyElement>),
    CachedLeaf,
}

#[doc(hidden)]
pub enum ViewPrepaintState {
    Rendered(AnyElement),
    Reused {
        delta: Point<Pixels>,
        mask: Option<ContentMask<Pixels>>,
    },
}

/// The element type for [`View`] implementations. Wraps a `View` and hooks it
/// into layout, prepaint, and paint. Constructed via [`ViewElement::new`].
#[doc(hidden)]
pub struct ViewElement<V: View> {
    view: Option<V>,
    entity_id: Option<EntityId>,
    cache: Option<StyleRefinement>,
    isolated: bool,
    on_reuse: Option<Box<dyn FnMut(Point<Pixels>)>>,
    #[cfg(debug_assertions)]
    source: &'static core::panic::Location<'static>,
}

impl<V: View> ViewElement<V> {
    /// Wrap a [`View`] as an element.
    #[track_caller]
    pub fn new(view: V) -> Self {
        let entity_id = view.entity_id();
        ViewElement {
            entity_id,
            cache: None,
            isolated: false,
            on_reuse: None,
            view: Some(view),
            #[cfg(debug_assertions)]
            source: core::panic::Location::caller(),
        }
    }

    /// Isolate this cached view so that when it re-renders on a cache miss,
    /// it does not force nested cached child views to miss via `window.refreshing`.
    pub fn isolated(mut self) -> Self {
        self.isolated = true;
        self
    }

    /// Invoked during `paint` when a cached view is reused at a translated
    /// origin (`delta != 0`), so paint-phase side tables can shift cached boxes.
    pub fn on_reuse(mut self, f: impl FnMut(Point<Pixels>) + 'static) -> Self {
        self.on_reuse = Some(Box::new(f));
        self
    }

    /// Enable caching of this view's rendered subtree, laid out at `style`.
    /// The composer supplies the layout style because caching skips rendering
    /// the contents to measure them.
    ///
    /// Crate-private on purpose: caching is only sound for entity-backed views,
    /// where [`Context::notify`] is the contract that busts the cache. A stateless
    /// view has no such contract, so a frozen subtree could never be invalidated.
    /// Reach this through [`Entity::cached`] or [`AnyView::cached`], which are
    /// entity-backed by construction.
    pub(crate) fn cached(mut self, style: StyleRefinement) -> Self {
        self.cache = Some(style);
        self
    }
}

impl<V: View> IntoElement for ViewElement<V> {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

pub(crate) struct ViewElementState {
    pub(crate) prepaint_range: Range<PrepaintStateIndex>,
    pub(crate) paint_range: Range<PaintIndex>,
    pub(crate) cache_key: ViewElementCacheKey,
    accessed_entities: FxHashSet<EntityId>,
    pub(crate) last_visited_frame: u64,
    pub(crate) last_painted_frame: u64,
}

pub(crate) struct ViewElementCacheKey {
    pub(crate) bounds: Bounds<Pixels>,
    pub(crate) content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    element_scale: ElementScale,
    rem_size: Pixels,
}

/// True when the newly visible portion of `bounds` (shifted back by `-delta` into
/// the cached frame's coordinates) lies wholly inside `prev_mask`, meaning no
/// primitive that was culled on the cached frame can become newly visible.
fn content_mask_allows_reuse(
    prev_mask: ContentMask<Pixels>,
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    delta: Point<Pixels>,
) -> bool {
    let new_visible = bounds.intersect(&content_mask.bounds);
    if new_visible.is_empty() {
        return true;
    }
    const EPS: f32 = 1e-3;
    let shifted_left = f32::from(new_visible.origin.x - delta.x);
    let shifted_top = f32::from(new_visible.origin.y - delta.y);
    let shifted_right = shifted_left + f32::from(new_visible.size.width);
    let shifted_bottom = shifted_top + f32::from(new_visible.size.height);

    let prev_left = f32::from(prev_mask.bounds.origin.x);
    let prev_top = f32::from(prev_mask.bounds.origin.y);
    let prev_right = prev_left + f32::from(prev_mask.bounds.size.width);
    let prev_bottom = prev_top + f32::from(prev_mask.bounds.size.height);

    shifted_left >= prev_left - EPS
        && shifted_top >= prev_top - EPS
        && shifted_right <= prev_right + EPS
        && shifted_bottom <= prev_bottom + EPS
}

impl<V: View> Element for ViewElement<V> {
    type RequestLayoutState = ViewRequestLayoutState;
    type PrepaintState = ViewPrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.entity_id.map(ElementId::View)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        return Some(self.source);

        #[cfg(not(debug_assertions))]
        return None;
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path: create a reactive boundary.
            window.with_rendered_view(entity_id, |window| {
                let caching_disabled = window.is_inspector_picking(cx) || window.is_a11y_active();
                match (self.cache.as_ref(), caching_disabled) {
                    (Some(style), false) => {
                        let mut root_style = Style::default();
                        root_style.refine(style);
                        let layout_id = window.request_layout(root_style, None, cx);
                        (layout_id, ViewRequestLayoutState::CachedLeaf)
                    }
                    _ => {
                        let mut element = self
                            .view
                            .take()
                            .unwrap()
                            .render(window, cx)
                            .into_any_element();
                        let layout_id = element.request_layout(window, cx);
                        (layout_id, ViewRequestLayoutState::Uncached(Some(element)))
                    }
                }
            })
        } else {
            // Stateless path: isolate subtree via type name (no entity identity).
            window.with_id(
                ElementId::Name(std::any::type_name::<V>().into()),
                |window| {
                    let mut element = self
                        .view
                        .take()
                        .unwrap()
                        .render(window, cx)
                        .into_any_element();
                    let layout_id = element.request_layout(window, cx);
                    (layout_id, ViewRequestLayoutState::Uncached(Some(element)))
                },
            )
        }
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> ViewPrepaintState {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            window.set_view_id(entity_id);
            window.with_rendered_view(entity_id, |window| match request_layout {
                ViewRequestLayoutState::Uncached(element) => {
                    let mut element = element.take().unwrap();
                    if self.cache.is_some() {
                        window.record_view_cache_event(entity_id, Some(ViewCacheMissReason::A11y));
                    }
                    element.prepaint(window, cx);
                    ViewPrepaintState::Rendered(element)
                }
                ViewRequestLayoutState::CachedLeaf => {
                    window.with_element_state::<ViewElementState, _>(
                        global_id.unwrap(),
                        |element_state, window| {
                            let content_mask = window.content_mask();
                            let text_style = window.text_style();
                            let element_scale = window.element_scale();
                            let rem_size = window.rem_size();

                            let previous_frame = window.previous_frame();
                            let mut reuse_delta = Point::default();
                            let mut reuse_mask: Option<ContentMask<Pixels>> = None;
                            let miss_reason = match element_state.as_ref() {
                                None => Some(ViewCacheMissReason::New),
                                Some(state) => {
                                    let delta = bounds.origin - state.cache_key.bounds.origin;
                                    let same_size = state.cache_key.bounds.size == bounds.size;
                                    let bounds_reusable = state.cache_key.bounds == bounds
                                        || (same_size && element_scale.is_identity());
                                    let mask_reusable = (state.cache_key.content_mask
                                        == content_mask
                                        && delta.is_zero())
                                        || (bounds_reusable
                                            && element_scale.is_identity()
                                            && content_mask_allows_reuse(
                                                state.cache_key.content_mask,
                                                bounds,
                                                content_mask,
                                                delta,
                                            ));

                                    if previous_frame == 0
                                        || state.last_visited_frame != previous_frame
                                        || state.last_painted_frame != previous_frame
                                    {
                                        Some(ViewCacheMissReason::New)
                                    } else if window.dirty_views.contains(&entity_id) {
                                        Some(ViewCacheMissReason::Dirty)
                                    } else if window.refreshing {
                                        Some(ViewCacheMissReason::Refresh)
                                    } else if !bounds_reusable {
                                        Some(ViewCacheMissReason::Bounds)
                                    } else if !mask_reusable {
                                        Some(ViewCacheMissReason::ContentMask)
                                    } else if state.cache_key.text_style != text_style {
                                        Some(ViewCacheMissReason::TextStyle)
                                    } else if state.cache_key.element_scale != element_scale {
                                        Some(ViewCacheMissReason::Scale)
                                    } else if state.cache_key.rem_size != rem_size {
                                        Some(ViewCacheMissReason::RemSize)
                                    } else {
                                        reuse_delta = delta;
                                        if !delta.is_zero()
                                            || state.cache_key.content_mask != content_mask
                                        {
                                            reuse_mask = Some(content_mask);
                                        }
                                        None
                                    }
                                }
                            };

                            if let Some(mut element_state) = element_state
                                && miss_reason.is_none()
                                && window.can_reuse_prepaint(&element_state.prepaint_range)
                                && window.can_reuse_paint(&element_state.paint_range)
                            {
                                window.record_view_cache_event(entity_id, None);
                                let prepaint_start = window.prepaint_index();
                                window.reuse_prepaint_with_offset(
                                    element_state.prepaint_range.clone(),
                                    reuse_delta,
                                    reuse_mask,
                                );
                                cx.entities
                                    .extend_accessed(&element_state.accessed_entities);
                                let prepaint_end = window.prepaint_index();
                                element_state.prepaint_range = prepaint_start..prepaint_end;
                                element_state.cache_key.bounds = bounds;
                                let mut shifted_prev = element_state.cache_key.content_mask;
                                shifted_prev.bounds.origin += reuse_delta;
                                element_state.cache_key.content_mask =
                                    shifted_prev.intersect(&content_mask);
                                element_state.last_visited_frame = window.frame_number;

                                return (
                                    ViewPrepaintState::Reused {
                                        delta: reuse_delta,
                                        mask: reuse_mask,
                                    },
                                    element_state,
                                );
                            }

                            window.record_view_cache_event(
                                entity_id,
                                Some(miss_reason.unwrap_or(ViewCacheMissReason::New)),
                            );

                            let refreshing = if self.isolated {
                                window.refreshing
                            } else {
                                mem::replace(&mut window.refreshing, true)
                            };
                            let prepaint_start = window.prepaint_index();
                            let (element, accessed_entities) =
                                cx.detect_accessed_entities(|cx| {
                                    cx.entities.accessed_entities.get_mut().insert(entity_id);
                                    let mut element = self
                                        .view
                                        .take()
                                        .unwrap()
                                        .render(window, cx)
                                        .into_any_element();
                                    element.layout_as_root(bounds.size.into(), window, cx);
                                    element.prepaint_at(bounds.origin, window, cx);
                                    element
                                });

                            window.seal_hitbox_base_masks_since(&prepaint_start);
                            let prepaint_end = window.prepaint_index();
                            window.refreshing = refreshing;

                            (
                                ViewPrepaintState::Rendered(element),
                                ViewElementState {
                                    accessed_entities,
                                    prepaint_range: prepaint_start..prepaint_end,
                                    paint_range: PaintIndex::default()..PaintIndex::default(),
                                    cache_key: ViewElementCacheKey {
                                        bounds,
                                        content_mask,
                                        text_style,
                                        element_scale,
                                        rem_size,
                                    },
                                    last_visited_frame: window.frame_number,
                                    last_painted_frame: 0,
                                },
                            )
                        },
                    )
                }
            })
        } else {
            // Stateless path: just prepaint the element.
            let mut element = match request_layout {
                ViewRequestLayoutState::Uncached(el) => el.take().unwrap(),
                _ => unreachable!("stateless view always uses Uncached"),
            };
            window.with_id(
                ElementId::Name(std::any::type_name::<V>().into()),
                |window| {
                    element.prepaint(window, cx);
                },
            );
            ViewPrepaintState::Rendered(element)
        }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            window.with_rendered_view(entity_id, |window| match request_layout {
                ViewRequestLayoutState::CachedLeaf => {
                    window.with_element_state::<ViewElementState, _>(
                        global_id.unwrap(),
                        |element_state, window| {
                            let mut element_state = element_state.unwrap();

                            let paint_start = window.paint_index();

                            match element {
                                ViewPrepaintState::Rendered(element) => {
                                    let refreshing = if self.isolated {
                                        window.refreshing
                                    } else {
                                        mem::replace(&mut window.refreshing, true)
                                    };
                                    element.paint(window, cx);
                                    window.refreshing = refreshing;
                                }
                                ViewPrepaintState::Reused { delta, mask } => {
                                    window.reuse_paint_with_offset(
                                        element_state.paint_range.clone(),
                                        *delta,
                                        *mask,
                                    );
                                    if !delta.is_zero()
                                        && let Some(on_reuse) = self.on_reuse.as_mut()
                                    {
                                        on_reuse(*delta);
                                    }
                                }
                            }

                            let paint_end = window.paint_index();
                            element_state.paint_range = paint_start..paint_end;
                            element_state.last_painted_frame = window.frame_number;

                            ((), element_state)
                        },
                    )
                }
                ViewRequestLayoutState::Uncached(_) => {
                    if let ViewPrepaintState::Rendered(el) = element {
                        el.paint(window, cx);
                    }
                }
            });
        } else {
            // Stateless path: just paint the element.
            if let ViewPrepaintState::Rendered(el) = element {
                window.with_id(
                    ElementId::Name(std::any::type_name::<V>().into()),
                    |window| {
                        el.paint(window, cx);
                    },
                );
            }
        }
    }
}

/// A view that renders nothing
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as gpui;
    use crate::{
        AppContext as _, Context, Render, StyleRefinement, TestAppContext, div, prelude::*, px,
    };
    use std::cell::Cell;
    use std::rc::Rc;

    #[gpui::test]
    async fn nested_isolated_cached_view_relocates_indices_and_invalidates_on_bounds_or_dirty(
        cx: &mut TestAppContext,
    ) {
        let child_render_count = Rc::new(Cell::new(0));
        let click_count = Rc::new(Cell::new(0));

        struct NestedChild {
            render_count: Rc<Cell<usize>>,
            click_count: Rc<Cell<usize>>,
        }

        impl Render for NestedChild {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                self.render_count.set(self.render_count.get() + 1);
                let click_count = self.click_count.clone();
                div()
                    .id("nested-child-btn")
                    .w(px(50.0))
                    .h(px(30.0))
                    .bg(crate::red())
                    .on_click(move |_, _, _| {
                        click_count.set(click_count.get() + 1);
                    })
            }
        }

        struct NestedParent {
            child: Entity<NestedChild>,
        }

        impl Render for NestedParent {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut style = StyleRefinement::default();
                style.size.width = Some(px(100.0).into());
                style.size.height = Some(px(50.0).into());
                div()
                    .w(px(100.0))
                    .h(px(50.0))
                    .child(AnyView::from(self.child.clone()).cached(style).isolated())
            }
        }

        struct NestedRoot {
            extra_overlay_quads: usize,
            top_spacer: Pixels,
            parent: Entity<NestedParent>,
        }

        impl Render for NestedRoot {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut parent_style = StyleRefinement::default();
                parent_style.size.width = Some(px(100.0).into());
                parent_style.size.height = Some(px(50.0).into());
                let mut container = div().relative().flex().flex_col().w(px(200.0)).h(px(200.0));
                for i in 0..self.extra_overlay_quads {
                    // Absolute quads precede parent in prepaint/paint buffers without changing parent bounds.
                    container = container.child(
                        div()
                            .id(("overlay-quad", i))
                            .absolute()
                            .left(px(120.0))
                            .top(px((i as f32) * 12.0))
                            .w(px(10.0))
                            .h(px(10.0))
                            .bg(crate::blue()),
                    );
                }
                if self.top_spacer > px(0.0) {
                    container = container.child(div().w(px(10.0)).h(self.top_spacer));
                }
                container.child(
                    AnyView::from(self.parent.clone())
                        .cached(parent_style)
                        .isolated(),
                )
            }
        }

        let child = cx.new(|_| NestedChild {
            render_count: child_render_count.clone(),
            click_count: click_count.clone(),
        });
        let parent = cx.new(|_| NestedParent {
            child: child.clone(),
        });
        let (root, vcx) = cx.add_window_view(|_, _| NestedRoot {
            extra_overlay_quads: 0,
            top_spacer: px(0.0),
            parent: parent.clone(),
        });

        // Frame 1: initial draw (performed by add_window_view), child renders once.
        assert_eq!(child_render_count.get(), 1);

        // Frame 2: root inserts absolute quads before parent, shifting scene/hitbox indices while
        // keeping parent's bounds identical. Parent hits cache and relocates child's cached ranges.
        vcx.update_entity(&root, |r, cx| {
            r.extra_overlay_quads = 2;
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(child_render_count.get(), 1);

        // Frame 3: parent misses cache (dirty), child is clean and must HIT via relocated indices.
        vcx.update_entity(&parent, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(child_render_count.get(), 1);

        // Verify child's click hitbox and mouse listener work after relocation.
        // Note: simulate_click dispatches MouseDown + MouseUp, each triggering a window refresh.
        vcx.simulate_click(crate::point(px(25.0), px(15.0)), crate::Modifiers::default());
        assert_eq!(click_count.get(), 1);
        let renders_after_click1 = child_render_count.get();

        // Frame 4: shifting parent's origin by +20px (pure translation, same size)
        // must REUSE cached prepaint/paint and relocate hitboxes without re-rendering child!
        vcx.update_entity(&root, |r, cx| {
            r.top_spacer = px(20.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(child_render_count.get(), renders_after_click1);

        // Verify child's click target moved to its new position (y = 20..50, x = 0..50).
        vcx.simulate_click(crate::point(px(25.0), px(35.0)), crate::Modifiers::default());
        assert_eq!(click_count.get(), 2);
        let renders_after_click2 = child_render_count.get();

        // Frame 5: marking child itself dirty must miss even after parent hits.
        vcx.update_entity(&root, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(child_render_count.get(), renders_after_click2);

        vcx.update_entity(&child, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert_eq!(child_render_count.get(), renders_after_click2 + 1);
    }

    #[gpui::test]
    async fn cached_view_reuses_on_translation_and_shrinking_mask_but_misses_on_size_or_expanding_mask(
        cx: &mut TestAppContext,
    ) {
        let child_renders = Rc::new(Cell::new(0));
        let last_reuse_delta = Rc::new(Cell::new(Point::default()));

        struct LeafView {
            renders: Rc<Cell<usize>>,
        }
        impl Render for LeafView {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div().w_full().h_full().bg(crate::red())
            }
        }

        struct Host {
            leaf: Entity<LeafView>,
            offset_x: Pixels,
            offset_y: Pixels,
            width: Pixels,
            clip_height: Pixels,
            last_reuse_delta: Rc<Cell<Point<Pixels>>>,
        }
        impl Render for Host {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut leaf_style = StyleRefinement::default();
                leaf_style.size.width = Some(self.width.into());
                leaf_style.size.height = Some(px(100.0).into());
                let delta_cell = self.last_reuse_delta.clone();
                div()
                    .w(px(200.0))
                    .h(self.clip_height)
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left(self.offset_x)
                            .top(self.offset_y)
                            .child(
                                AnyView::from(self.leaf.clone())
                                    .cached(leaf_style)
                                    .isolated()
                                    .on_reuse(move |delta| delta_cell.set(delta)),
                            ),
                    )
            }
        }

        let leaf = cx.new(|_| LeafView {
            renders: child_renders.clone(),
        });
        let (host, vcx) = cx.add_window_view(|_, _| Host {
            leaf: leaf.clone(),
            offset_x: px(0.0),
            offset_y: px(0.0),
            width: px(100.0),
            clip_height: px(200.0),
            last_reuse_delta: last_reuse_delta.clone(),
        });
        assert_eq!(child_renders.get(), 1);

        // Pure translation with full visibility -> cache HIT, on_reuse receives exact delta.
        vcx.update_entity(&host, |h, cx| {
            h.offset_x = px(15.0);
            h.offset_y = px(25.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(child_renders.get(), 1);
        assert_eq!(last_reuse_delta.get(), crate::point(px(15.0), px(25.0)));

        // Shrinking content_mask (200 -> 60) -> still a subset of previous mask, cache HIT.
        vcx.update_entity(&host, |h, cx| {
            h.clip_height = px(60.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(child_renders.get(), 1);

        // Expanding content_mask (60 -> 150) reveals previously clipped region -> MUST MISS!
        vcx.update_entity(&host, |h, cx| {
            h.clip_height = px(150.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(child_renders.get(), 2);

        // Changing size (width 100 -> 120) -> MUST MISS!
        vcx.update_entity(&host, |h, cx| {
            h.width = px(120.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(child_renders.get(), 3);
    }

    #[gpui::test]
    async fn cached_view_reuses_and_dynamically_modulates_opacity_without_baking(
        cx: &mut TestAppContext,
    ) {
        let outer_cached_renders = Rc::new(Cell::new(0));
        let inner_cached_renders = Rc::new(Cell::new(0));
        let cache_events: Rc<std::cell::RefCell<Vec<(EntityId, Option<ViewCacheMissReason>)>>> =
            Rc::new(std::cell::RefCell::new(Vec::new()));

        struct InnerLeaf {
            renders: Rc<Cell<usize>>,
        }
        impl Render for InnerLeaf {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                div()
                    .w(px(40.0))
                    .h(px(20.0))
                    .bg(crate::blue())
                    .child(crate::canvas(
                        |_, _, _| {},
                        |bounds, _, window, _| {
                            window.paint_underline(
                                bounds.origin,
                                bounds.size.width,
                                &crate::UnderlineStyle {
                                    color: Some(crate::white()),
                                    thickness: px(2.0),
                                    wavy: false,
                                },
                            );
                            let scale = window.scale_factor();
                            let tile = crate::AtlasTile {
                                texture_id: crate::AtlasTextureId {
                                    index: 0,
                                    kind: crate::AtlasTextureKind::Monochrome,
                                },
                                tile_id: crate::TileId(1),
                                padding: 0,
                                bounds: crate::Bounds::new(
                                    crate::point(crate::DevicePixels(0), crate::DevicePixels(0)),
                                    crate::size(crate::DevicePixels(8), crate::DevicePixels(8)),
                                ),
                            };
                            window.next_frame.scene.insert_primitive(crate::MonochromeSprite {
                                order: 0,
                                pad: 0,
                                bounds: bounds.scale(scale),
                                content_mask: window.content_mask().scale(scale),
                                color: crate::white(),
                                tile,
                                transformation: crate::TransformationMatrix::unit(),
                            });
                        },
                    )
                    .size_full())
            }
        }

        struct OuterCached {
            renders: Rc<Cell<usize>>,
            inner: Entity<InnerLeaf>,
        }
        impl Render for OuterCached {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                self.renders.set(self.renders.get() + 1);
                let mut inner_style = StyleRefinement::default();
                inner_style.size.width = Some(px(40.0).into());
                inner_style.size.height = Some(px(20.0).into());
                div()
                    .w_full()
                    .h_full()
                    .bg(crate::red())
                    .border_1()
                    .border_color(crate::green())
                    .shadow(vec![crate::BoxShadow {
                        color: crate::Hsla {
                            h: 0.0,
                            s: 0.0,
                            l: 0.0,
                            a: 0.8,
                        },
                        offset: crate::point(px(0.0), px(4.0)),
                        blur_radius: px(4.0),
                        spread_radius: px(0.0),
                        inset: false,
                    }])
                    .child(
                        div()
                            .opacity(0.5)
                            .child(AnyView::from(self.inner.clone()).cached(inner_style).isolated()),
                    )
            }
        }

        struct OpacityHost {
            cached: Entity<OuterCached>,
            opacity: f32,
            offset_x: Pixels,
        }
        impl Render for OpacityHost {
            fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                let mut cached_style = StyleRefinement::default();
                cached_style.size.width = Some(px(100.0).into());
                cached_style.size.height = Some(px(60.0).into());
                div()
                    .w(px(200.0))
                    .h(px(200.0))
                    .child(
                        div()
                            .absolute()
                            .left(self.offset_x)
                            .top(px(0.0))
                            .opacity(self.opacity)
                            .child(AnyView::from(self.cached.clone()).cached(cached_style).isolated()),
                    )
            }
        }

        let inner = cx.new(|_| InnerLeaf {
            renders: inner_cached_renders.clone(),
        });
        let cached = cx.new(|_| OuterCached {
            renders: outer_cached_renders.clone(),
            inner: inner.clone(),
        });
        let events_clone = cache_events.clone();
        // Start at opacity 0.0 (worst case: first paint at completely transparent!).
        let (host, vcx) = cx.add_window_view(|window, _| {
            window.set_view_cache_observer(Some(Box::new(move |id, reason| {
                events_clone.borrow_mut().push((id, reason));
            })));
            OpacityHost {
                cached: cached.clone(),
                opacity: 0.0,
                offset_x: px(0.0),
            }
        });
        assert_eq!(outer_cached_renders.get(), 1);
        assert_eq!(inner_cached_renders.get(), 1);

        let inspect_alphas =
            |vcx: &mut crate::VisualTestContext| -> (f32, f32, f32, f32, f32, f32) {
                vcx.update(|window, _| {
                    let scene = &window.rendered_frame.scene;
                    let red_quad = scene
                        .quads
                        .iter()
                        .find(|q| {
                            q.background
                                .as_solid()
                                .is_some_and(|c| (c.h - crate::red().h).abs() < 1e-3 && c.l > 0.1)
                        })
                        .expect("expected outer red background quad");
                    // GPUI paints borders in a separate outline quad after children.
                    let border_quad = scene
                        .quads
                        .iter()
                        .find(|q| {
                            (q.border_color.h - crate::green().h).abs() < 1e-3
                                && q.border_color.l > 0.1
                        })
                        .expect("expected outer green border quad");
                    let shadow = scene
                        .shadows
                        .first()
                        .expect("expected outer shadow primitive");
                    let blue_quad = scene
                        .quads
                        .iter()
                        .find(|q| {
                            q.background
                                .as_solid()
                                .is_some_and(|c| (c.h - crate::blue().h).abs() < 1e-3 && c.l > 0.1)
                        })
                        .expect("expected inner blue quad");
                    let sprite = scene
                        .monochrome_sprites
                        .first()
                        .expect("expected inner monochrome sprite");
                    let underline = scene
                        .underlines
                        .first()
                        .expect("expected inner underline");
                    (
                        red_quad.background.as_solid().unwrap().a,
                        border_quad.border_color.a,
                        shadow.color.a,
                        blue_quad.background.as_solid().unwrap().a,
                        sprite.color.a,
                        underline.color.a,
                    )
                })
            };

        // Frame 1 (opacity 0.0): all primitives emitted with 0.0 alpha.
        let (bg0, border0, shadow0, inner0, sprite0, underline0) = inspect_alphas(vcx);
        assert_eq!(bg0, 0.0);
        assert_eq!(border0, 0.0);
        assert_eq!(shadow0, 0.0);
        assert_eq!(inner0, 0.0);
        assert_eq!(sprite0, 0.0);
        assert_eq!(underline0, 0.0);

        // Frame 2 (opacity 0.0 -> 1.0 + translate): 100% cache hit (0 misses), full alpha restored!
        cache_events.borrow_mut().clear();
        vcx.update_entity(&host, |h, cx| {
            h.opacity = 1.0;
            h.offset_x = px(16.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(outer_cached_renders.get(), 1);
        assert_eq!(inner_cached_renders.get(), 1);
        assert!(
            cache_events.borrow().iter().all(|(_, reason)| reason.is_none()),
            "expected zero cache misses on 0.0 -> 1.0, got {:?}",
            cache_events.borrow()
        );
        let (bg1, border1, shadow1, inner1, sprite1, underline1) = inspect_alphas(vcx);
        assert!((bg1 - 1.0).abs() < 1e-5, "bg1={bg1}");
        assert!((border1 - 1.0).abs() < 1e-5, "border1={border1}");
        assert!((shadow1 - 0.8).abs() < 1e-5, "shadow1={shadow1}");
        assert!((inner1 - 0.5).abs() < 1e-5, "inner1={inner1}");
        assert!((sprite1 - 0.5).abs() < 1e-5, "sprite1={sprite1}");
        assert!((underline1 - 0.5).abs() < 1e-5, "underline1={underline1}");

        // Frame 3 (opacity 1.0 -> 0.4 + translate): 100% cache hit, modulated to 0.4 / 0.32 / 0.2!
        cache_events.borrow_mut().clear();
        vcx.update_entity(&host, |h, cx| {
            h.opacity = 0.4;
            h.offset_x = px(8.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(outer_cached_renders.get(), 1);
        assert_eq!(inner_cached_renders.get(), 1);
        assert!(
            cache_events.borrow().iter().all(|(_, reason)| reason.is_none()),
            "expected zero cache misses on 1.0 -> 0.4, got {:?}",
            cache_events.borrow()
        );
        let (bg2, border2, shadow2, inner2, sprite2, underline2) = inspect_alphas(vcx);
        assert!((bg2 - 0.4).abs() < 1e-5, "bg2={bg2}");
        assert!((border2 - 0.4).abs() < 1e-5, "border2={border2}");
        assert!((shadow2 - 0.32).abs() < 1e-5, "shadow2={shadow2}");
        assert!((inner2 - 0.2).abs() < 1e-5, "inner2={inner2}");
        assert!((sprite2 - 0.2).abs() < 1e-5, "sprite2={sprite2}");
        assert!((underline2 - 0.2).abs() < 1e-5, "underline2={underline2}");

        // Frame 4 (opacity 0.4 -> 0.0 + translate, exit): 100% cache hit, all 0.0!
        cache_events.borrow_mut().clear();
        vcx.update_entity(&host, |h, cx| {
            h.opacity = 0.0;
            h.offset_x = px(-16.0);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(outer_cached_renders.get(), 1);
        assert_eq!(inner_cached_renders.get(), 1);
        assert!(
            cache_events.borrow().iter().all(|(_, reason)| reason.is_none()),
            "expected zero cache misses on 0.4 -> 0.0, got {:?}",
            cache_events.borrow()
        );
        let (bg3, border3, shadow3, inner3, sprite3, underline3) = inspect_alphas(vcx);
        assert_eq!(bg3, 0.0);
        assert_eq!(border3, 0.0);
        assert_eq!(shadow3, 0.0);
        assert_eq!(inner3, 0.0);
        assert_eq!(sprite3, 0.0);
        assert_eq!(underline3, 0.0);
    }
}
