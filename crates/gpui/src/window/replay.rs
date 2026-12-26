use crate::text_system::LineLayoutIndex;
use crate::window::frame_records::FrameRecordId;
use crate::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, EntityId, GlobalElementId, Pixels, Size,
    TextStyle, Window,
};
use crate::{ElementScale, IsZero, Point, ViewCacheMissReason};
use gpui_util::collections::FxHashSet;
use std::{mem, ops::Range};

struct ViewRecording {
    record: FrameRecordId,
    reuse_delta: Point<Pixels>,
    prepaint_layouts: (u64, Range<LineLayoutIndex>),
    paint_layouts: (u64, Range<LineLayoutIndex>),
    cache_key: ViewCacheKey,
    /// Reads from both phases, restored during prepaint replay so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
}

struct ViewCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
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

            window.with_element_state_mut::<ViewRecording, _>(global_id.unwrap(), |slot, window| {
                let content_mask = window.content_mask();
                let element_scale = window.element_scale();
                let text_style = window.text_style();
                let rem_size = window.rem_size();

                let mut reuse_delta = Point::default();
                let mut reuse_mask: Option<ContentMask<Pixels>> = None;
                if let Some(state) = slot.as_mut() {
                    let (shift, mask) = window
                        .rendered_frame
                        .records
                        .inherited_transform(state.record);
                    state.cache_key.bounds.origin += shift;
                    state.cache_key.content_mask.bounds.origin += shift;
                    if let Some(mask) = mask {
                        state.cache_key.content_mask =
                            state.cache_key.content_mask.intersect(&mask);
                    }
                }
                let miss_reason = match slot.as_ref() {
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

                        if !window.rendered_frame.records.is_reusable(state.record)
                            || !window.outer_groups_match(state.record)
                        {
                            Some(ViewCacheMissReason::New)
                        } else if window.is_a11y_active() {
                            Some(ViewCacheMissReason::A11y)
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
                            if !delta.is_zero() || state.cache_key.content_mask != content_mask {
                                reuse_mask = Some(content_mask);
                            }
                            None
                        }
                    }
                };

                if let Some(recording) = slot.as_mut()
                    && miss_reason.is_none()
                {
                    window.record_view_cache_event(entity_id, None);
                    let scale = window.scale_factor();
                    window.rendered_frame.records.relocate(
                        recording.record,
                        reuse_delta,
                        reuse_mask,
                        scale,
                    );
                    window.relocate_deferred(recording.record, reuse_delta, reuse_mask, scale);
                    recording.cache_key.bounds = bounds;
                    recording.cache_key.content_mask.bounds.origin += reuse_delta;
                    recording.cache_key.content_mask =
                        recording.cache_key.content_mask.intersect(&content_mask);
                    recording.reuse_delta = reuse_delta;
                    window.reuse_prepaint_record(recording.record);
                    cx.replay_accessed_entities(&recording.accessed_entities);
                    return None;
                }
                window.record_view_cache_event(entity_id, miss_reason);
                let cache_key = ViewCacheKey {
                    bounds,
                    content_mask,
                    text_style,
                    element_scale,
                    rem_size,
                    inherited_opacity: (!isolated).then(|| window.element_opacity().to_bits()),
                };
                let layout_start = window.text_system.layout_index();
                let (record, (element, mut accessed_entities)) =
                    window.with_view_refresh(isolated, |window| {
                        window.record_prepaint(|window| {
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
                window.rendered_frame.records.seal_hitboxes(record);
                let prepaint_layouts = (
                    window.rendered_frame.records.generation(),
                    layout_start..window.text_system.layout_index(),
                );

                *slot = Some(ViewRecording {
                    record,
                    reuse_delta: Point::default(),
                    prepaint_layouts,
                    paint_layouts: (0, LineLayoutIndex::default()..LineLayoutIndex::default()),
                    cache_key,
                    accessed_entities,
                });
                Some(element)
            })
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

            window.with_element_state_mut::<ViewRecording, _>(
                global_id.unwrap(),
                |recording, window| {
                    let recording = recording.as_mut().unwrap();
                    let opacity_bits = (!isolated).then(|| window.element_opacity().to_bits());

                    // Hover and drag-over styles use the current frame's hit test, which isn't
                    // known until prepaint finishes. Keep the opacity that actually produced the
                    // output and schedule a correction if replay used a different opacity.
                    if let Some(element) = element {
                        let layout_start = window.text_system.layout_index();
                        let accessed_entities = window.with_view_refresh(isolated, |window| {
                            window.record_paint(recording.record, |window| {
                                let ((), accessed_entities) =
                                    cx.detect_accessed_entities(|cx| element.paint(window, cx));
                                accessed_entities
                            })
                        });
                        recording.accessed_entities.extend(accessed_entities);
                        recording.paint_layouts = (
                            window.rendered_frame.records.generation(),
                            layout_start..window.text_system.layout_index(),
                        );
                        recording.cache_key.inherited_opacity = opacity_bits;
                    } else {
                        window.reuse_paint_record(
                            recording.record,
                            &mut recording.prepaint_layouts,
                            &mut recording.paint_layouts,
                        );
                        if !recording.reuse_delta.is_zero()
                            && let Some(callback) = on_reuse.as_mut()
                        {
                            callback(recording.reuse_delta);
                        }
                        window.rebind_reused_outer_groups(recording.record, cx);
                        if recording.cache_key.inherited_opacity != opacity_bits {
                            window.request_animation_frame();
                        }
                    }
                },
            );
        });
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
