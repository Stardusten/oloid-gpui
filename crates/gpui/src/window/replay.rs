use crate::window::{PaintIndex, PrepaintStateIndex};
use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, EntityId, GlobalElementId, Pixels, Size,
    TextStyle, Window,
};
use crate::{ElementScale, IsZero, Point, ViewCacheMissReason};
use gpui_util::collections::FxHashSet;
use std::{mem, ops::Range};

pub(crate) struct ViewElementState {
    pub(crate) prepaint_range: Range<PrepaintStateIndex>,
    pub(crate) paint_range: Range<PaintIndex>,
    pub(crate) cache_key: ViewElementCacheKey,
    reuse_delta: Point<Pixels>,
    reuse_mask: Option<ContentMask<Pixels>>,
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
    inherited_opacity: Option<u32>,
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

impl Window {
    pub(super) fn begin_replay_frame(&mut self) {
        self.next_frame.generation = self.rendered_frame.generation.wrapping_add(1);
    }

    #[inline(never)]
    pub(crate) fn prepaint_view(
        &mut self,
        isolated: bool,
        cached: bool,
        entity_id: EntityId,
        global_id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
        render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
    ) -> Option<AnyElement> {
        self.set_view_id(entity_id);
        self.with_rendered_view(entity_id, |window| {
            if let Some(mut element) = element.take() {
                if cached {
                    window.record_view_cache_event(entity_id, Some(ViewCacheMissReason::A11y));
                }
                element.prepaint(window, cx);
                return Some(element);
            }

            window.with_element_state::<ViewElementState, _>(
                global_id.unwrap(),
                |element_state, window| {
                    let content_mask = window.content_mask();
                    let element_scale = window.element_scale();
                    let text_style = window.text_style();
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
                            let mask_reusable = (state.cache_key.content_mask == content_mask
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
                            } else if state.cache_key.inherited_opacity
                                != (!isolated).then(|| window.element_opacity().to_bits())
                            {
                                Some(ViewCacheMissReason::Opacity)
                            } else if state.cache_key.rem_size != rem_size {
                                Some(ViewCacheMissReason::RemSize)
                            } else {
                                reuse_delta = delta;
                                if !delta.is_zero() || state.cache_key.content_mask != content_mask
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
                        cx.replay_accessed_entities(&element_state.accessed_entities);
                        let prepaint_end = window.prepaint_index();
                        element_state.prepaint_range = prepaint_start..prepaint_end;
                        element_state.cache_key.bounds = bounds;
                        let mut shifted_prev = element_state.cache_key.content_mask;
                        shifted_prev.bounds.origin += reuse_delta;
                        element_state.cache_key.content_mask =
                            shifted_prev.intersect(&content_mask);
                        element_state.last_visited_frame = window.frame_number;

                        element_state.reuse_delta = reuse_delta;
                        element_state.reuse_mask = reuse_mask;
                        return (None, element_state);
                    }

                    window.record_view_cache_event(
                        entity_id,
                        Some(miss_reason.unwrap_or(ViewCacheMissReason::New)),
                    );
                    let ((element, mut accessed_entities), prepaint_range) = window
                        .with_view_refresh(isolated, |window| {
                            window.capture_prepaint(|window| {
                                cx.detect_accessed_entities(|cx| {
                                    let mut element = render(window, cx);
                                    element.layout_as_root(
                                        Size::<AvailableSpace>::from(bounds.size),
                                        window,
                                        cx,
                                    );
                                    element.prepaint_at(bounds.origin, window, cx);
                                    element
                                })
                            })
                        });
                    accessed_entities.insert(entity_id);
                    window.seal_hitbox_base_masks_since(&prepaint_range.start);
                    (
                        Some(element),
                        ViewElementState {
                            prepaint_range,
                            paint_range: PaintIndex::default()..PaintIndex::default(),
                            cache_key: ViewElementCacheKey {
                                bounds,
                                content_mask,
                                text_style,
                                element_scale,
                                rem_size,
                                inherited_opacity: (!isolated)
                                    .then(|| window.element_opacity().to_bits()),
                            },
                            accessed_entities,
                            last_visited_frame: window.frame_number,
                            last_painted_frame: 0,
                            reuse_delta: Point::default(),
                            reuse_mask: None,
                        },
                    )
                },
            )
        })
    }

    #[inline(never)]
    pub(crate) fn paint_view(
        &mut self,
        isolated: bool,
        on_reuse: &mut Option<Box<dyn FnMut(Point<Pixels>)>>,
        entity_id: EntityId,
        cached: bool,
        global_id: Option<&GlobalElementId>,
        element: &mut Option<AnyElement>,
        cx: &mut App,
    ) {
        self.with_rendered_view(entity_id, |window| {
            if window.is_inspector_picking(cx) || window.is_a11y_active() || !cached {
                element.as_mut().unwrap().paint(window, cx);
                return;
            }
            window.with_element_state::<ViewElementState, _>(
                global_id.unwrap(),
                |recording, window| {
                    let mut recording = recording.unwrap();
                    let ((), range) = window.capture_paint(|window| {
                        if let Some(element) = element {
                            recording.cache_key.inherited_opacity =
                                (!isolated).then(|| window.element_opacity().to_bits());
                            window.with_view_refresh(isolated, |window| {
                                let ((), entities) =
                                    cx.detect_accessed_entities(|cx| element.paint(window, cx));
                                recording.accessed_entities.extend(entities);
                            });
                        } else {
                            if !isolated
                                && recording.cache_key.inherited_opacity
                                    != Some(window.element_opacity().to_bits())
                            {
                                window.request_animation_frame();
                            }
                            window.reuse_paint_with_offset(
                                recording.paint_range.clone(),
                                recording.reuse_delta,
                                recording.reuse_mask,
                            );
                            if !recording.reuse_delta.is_zero()
                                && let Some(callback) = on_reuse.as_mut()
                            {
                                callback(recording.reuse_delta);
                            }
                        }
                    });
                    recording.paint_range = range;
                    recording.last_painted_frame = window.frame_number;
                    ((), recording)
                },
            )
        })
    }
    #[inline]
    pub(super) fn capture_prepaint<R>(
        &mut self,
        prepaint: impl FnOnce(&mut Self) -> R,
    ) -> (R, Range<PrepaintStateIndex>) {
        let start = self.prepaint_index();
        let result = prepaint(self);
        (result, start..self.prepaint_index())
    }

    #[inline]
    pub(super) fn capture_paint<R>(
        &mut self,
        paint: impl FnOnce(&mut Self) -> R,
    ) -> (R, Range<PaintIndex>) {
        let start = self.paint_index();
        let result = paint(self);
        (result, start..self.paint_index())
    }

    #[inline]
    fn with_view_refresh<R>(&mut self, isolated: bool, draw: impl FnOnce(&mut Self) -> R) -> R {
        if isolated {
            return draw(self);
        }
        let refreshing = mem::replace(&mut self.refreshing, true);
        let result = draw(self);
        self.refreshing = refreshing;
        result
    }
}
