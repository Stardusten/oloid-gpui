// todo("windows"): remove
#![cfg_attr(windows, allow(dead_code))]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    AtlasTextureId, AtlasTile, Background, Bounds, ContentMask, Corners, Edges, Hsla, IsZero,
    Pixels, Point, Radians, ScaledPixels, Size, bounds_tree::BoundsTree, point,
};
use std::{
    fmt::Debug,
    iter::Peekable,
    ops::{Add, Range, Sub},
    slice,
};

#[allow(non_camel_case_types, unused)]
#[expect(missing_docs)]
pub type PathVertex_ScaledPixels = PathVertex<ScaledPixels>;

#[expect(missing_docs)]
pub type DrawOrder = u32;

/// A boolean stored as a `u32` so that GPU-facing structs contain no
/// compiler-inserted padding bytes, which would be undefined behavior to
/// reinterpret as `&[u8]` when writing instance buffers. Guaranteed to be
/// `0` or `1` by construction; shaders read it as a `u32`/`uint`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct PaddedBool32(u32);

impl From<bool> for PaddedBool32 {
    fn from(value: bool) -> Self {
        PaddedBool32(value as u32)
    }
}

/// Axis-aligned 2D scale transform (`p' = p * scale + translate`) applied during prepaint and paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ElementScale {
    /// Horizontal and vertical scale factors.
    pub scale: Size<f32>,
    /// Translation in window pixels (`origin * (1 - scale)` for a single pivot).
    pub translate: Point<Pixels>,
}

impl Default for ElementScale {
    fn default() -> Self {
        Self::identity()
    }
}

impl ElementScale {
    /// Identity transform (`scale == 1.0`, zero translation).
    #[inline]
    pub const fn identity() -> Self {
        Self {
            scale: Size {
                width: 1.0,
                height: 1.0,
            },
            translate: Point {
                x: Pixels::ZERO,
                y: Pixels::ZERO,
            },
        }
    }

    /// Construct an axis-aligned scale around `origin` in window pixels.
    #[inline]
    pub fn around(scale_x: f32, scale_y: f32, origin: Point<Pixels>) -> Self {
        let sx = if scale_x.is_finite() {
            scale_x.max(0.0)
        } else {
            1.0
        };
        let sy = if scale_y.is_finite() {
            scale_y.max(0.0)
        } else {
            1.0
        };
        Self {
            scale: Size {
                width: sx,
                height: sy,
            },
            translate: Point::new(origin.x * (1.0 - sx), origin.y * (1.0 - sy)),
        }
    }

    /// Returns `true` when this transform has no effect.
    #[inline]
    pub fn is_identity(self) -> bool {
        self.scale.width == 1.0 && self.scale.height == 1.0 && self.translate.is_zero()
    }

    /// Compose `self` (outer) after `inner`: `self(inner(p))`.
    #[inline]
    pub fn compose(self, inner: Self) -> Self {
        Self {
            scale: Size {
                width: self.scale.width * inner.scale.width,
                height: self.scale.height * inner.scale.height,
            },
            translate: Point::new(
                inner.translate.x * self.scale.width + self.translate.x,
                inner.translate.y * self.scale.height + self.translate.y,
            ),
        }
    }

    /// Transform a point in window pixels.
    #[inline]
    pub fn apply_point(self, p: Point<Pixels>) -> Point<Pixels> {
        Point::new(
            p.x * self.scale.width + self.translate.x,
            p.y * self.scale.height + self.translate.y,
        )
    }

    /// Transform axis-aligned bounds in window pixels.
    #[inline]
    pub fn apply_bounds(self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds {
            origin: self.apply_point(bounds.origin),
            size: Size {
                width: bounds.size.width * self.scale.width,
                height: bounds.size.height * self.scale.height,
            },
        }
    }

    #[inline]
    pub(crate) fn to_scaled(self, scale_factor: f32) -> SceneScale {
        SceneScale {
            scale: self.scale,
            translate: self.translate.scale(scale_factor),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SceneScale {
    pub(crate) scale: Size<f32>,
    pub(crate) translate: Point<ScaledPixels>,
}

impl SceneScale {
    #[inline]
    fn apply_point(self, p: Point<ScaledPixels>) -> Point<ScaledPixels> {
        Point::new(
            ScaledPixels(p.x.0 * self.scale.width + self.translate.x.0),
            ScaledPixels(p.y.0 * self.scale.height + self.translate.y.0),
        )
    }

    #[inline]
    fn apply_bounds(self, bounds: Bounds<ScaledPixels>) -> Bounds<ScaledPixels> {
        Bounds {
            origin: self.apply_point(bounds.origin),
            size: Size {
                width: ScaledPixels(bounds.size.width.0 * self.scale.width),
                height: ScaledPixels(bounds.size.height.0 * self.scale.height),
            },
        }
    }

    #[inline]
    fn apply_corners(self, corners: Corners<ScaledPixels>) -> Corners<ScaledPixels> {
        let r = self.scale.width.min(self.scale.height);
        Corners {
            top_left: ScaledPixels(corners.top_left.0 * r),
            top_right: ScaledPixels(corners.top_right.0 * r),
            bottom_right: ScaledPixels(corners.bottom_right.0 * r),
            bottom_left: ScaledPixels(corners.bottom_left.0 * r),
        }
    }

    #[inline]
    fn apply_edges(self, edges: Edges<ScaledPixels>) -> Edges<ScaledPixels> {
        Edges {
            top: ScaledPixels(edges.top.0 * self.scale.height),
            right: ScaledPixels(edges.right.0 * self.scale.width),
            bottom: ScaledPixels(edges.bottom.0 * self.scale.height),
            left: ScaledPixels(edges.left.0 * self.scale.width),
        }
    }

    #[inline]
    fn apply_sprite_transformation(self, transform: TransformationMatrix) -> TransformationMatrix {
        if transform == TransformationMatrix::unit() {
            return transform;
        }
        let sx = self.scale.width;
        let sy = self.scale.height;
        if sx.abs() <= 1e-6 || sy.abs() <= 1e-6 {
            return transform;
        }
        let m_scale = TransformationMatrix {
            rotation_scale: [[sx, 0.0], [0.0, sy]],
            translation: [self.translate.x.0, self.translate.y.0],
        };
        let m_scale_inv = TransformationMatrix {
            rotation_scale: [[1.0 / sx, 0.0], [0.0, 1.0 / sy]],
            translation: [-self.translate.x.0 / sx, -self.translate.y.0 / sy],
        };
        m_scale.compose(transform).compose(m_scale_inv)
    }

    fn apply_primitive(self, primitive: &mut Primitive) {
        let r = self.scale.width.min(self.scale.height);
        match primitive {
            Primitive::Shadow(shadow) => {
                shadow.bounds = self.apply_bounds(shadow.bounds);
                shadow.corner_radii = self.apply_corners(shadow.corner_radii);
                shadow.blur_radius = ScaledPixels(shadow.blur_radius.0 * r);
                shadow.element_bounds = self.apply_bounds(shadow.element_bounds);
                shadow.element_corner_radii = self.apply_corners(shadow.element_corner_radii);
            }
            Primitive::Quad(quad) => {
                quad.bounds = self.apply_bounds(quad.bounds);
                quad.corner_radii = self.apply_corners(quad.corner_radii);
                quad.border_widths = self.apply_edges(quad.border_widths);
            }
            Primitive::Path(path) => {
                path.bounds = self.apply_bounds(path.bounds);
                path.start = self.apply_point(path.start);
                path.current = self.apply_point(path.current);
                for vertex in &mut path.vertices {
                    vertex.xy_position = self.apply_point(vertex.xy_position);
                }
            }
            Primitive::Underline(underline) => {
                underline.bounds = self.apply_bounds(underline.bounds);
                underline.thickness = ScaledPixels(underline.thickness.0 * self.scale.height);
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.bounds = self.apply_bounds(sprite.bounds);
                sprite.transformation = self.apply_sprite_transformation(sprite.transformation);
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.bounds = self.apply_bounds(sprite.bounds);
                sprite.transformation = self.apply_sprite_transformation(sprite.transformation);
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.bounds = self.apply_bounds(sprite.bounds);
                sprite.corner_radii = self.apply_corners(sprite.corner_radii);
            }
            Primitive::Surface(surface) => {
                surface.bounds = self.apply_bounds(surface.bounds);
            }
        }
    }
}

#[derive(Default)]
#[expect(missing_docs)]
pub struct Scene {
    pub(crate) paint_operations: Vec<PaintOperation>,
    primitive_bounds: BoundsTree<ScaledPixels>,
    layer_stack: Vec<DrawOrder>,
    scale_stack: Vec<SceneScale>,
    clip_stack: Vec<ContentMask<ScaledPixels>>,
    opacity_stack: Vec<f32>,
    pub shadows: Vec<Shadow>,
    pub quads: Vec<Quad>,
    pub paths: Vec<Path<ScaledPixels>>,
    pub underlines: Vec<Underline>,
    pub monochrome_sprites: Vec<MonochromeSprite>,
    pub subpixel_sprites: Vec<SubpixelSprite>,
    pub polychrome_sprites: Vec<PolychromeSprite>,
    pub surfaces: Vec<PaintSurface>,
}

#[expect(missing_docs)]
impl Scene {
    pub fn clear(&mut self) {
        self.paint_operations.clear();
        self.primitive_bounds.clear();
        self.layer_stack.clear();
        self.scale_stack.clear();
        self.clip_stack.clear();
        self.opacity_stack.clear();
        self.paths.clear();
        self.shadows.clear();
        self.quads.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.subpixel_sprites.clear();
        self.polychrome_sprites.clear();
        self.surfaces.clear();
    }

    pub fn len(&self) -> usize {
        self.paint_operations.len()
    }

    #[inline]
    pub(crate) fn push_scale(&mut self, scale: SceneScale) {
        self.scale_stack.push(scale);
    }

    #[inline]
    pub(crate) fn pop_scale(&mut self) {
        self.scale_stack.pop();
    }

    #[inline]
    pub(crate) fn push_clip(&mut self, mask: ContentMask<ScaledPixels>) {
        let effective = match self.clip_stack.last() {
            Some(current) => current.intersect(&mask),
            None => mask,
        };
        self.clip_stack.push(effective);
        self.paint_operations.push(PaintOperation::StartClip(mask));
    }

    #[inline]
    pub(crate) fn pop_clip(&mut self) {
        self.clip_stack.pop();
        self.paint_operations.push(PaintOperation::EndClip);
    }

    #[inline]
    pub(crate) fn push_opacity(&mut self, opacity: f32) {
        let clamped = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let effective = match self.opacity_stack.last().copied() {
            Some(current) => current * clamped,
            None => clamped,
        };
        self.opacity_stack.push(effective);
        self.paint_operations
            .push(PaintOperation::StartOpacity(clamped));
    }

    #[inline]
    pub(crate) fn pop_opacity(&mut self) {
        self.opacity_stack.pop();
        self.paint_operations.push(PaintOperation::EndOpacity);
    }

    pub fn push_layer(&mut self, bounds: Bounds<ScaledPixels>) {
        let order = self.primitive_bounds.insert(bounds);
        self.layer_stack.push(order);
        self.paint_operations
            .push(PaintOperation::StartLayer(bounds));
    }

    pub fn pop_layer(&mut self) {
        self.layer_stack.pop();
        self.paint_operations.push(PaintOperation::EndLayer);
    }

    pub fn insert_primitive(&mut self, primitive: impl Into<Primitive>) {
        let mut primitive = primitive.into();
        if let Some(scale) = self.scale_stack.last().copied() {
            scale.apply_primitive(&mut primitive);
        }
        self.push_primitive(primitive);
    }

    fn push_primitive(&mut self, mut primitive: Primitive) {
        let base_clipped_bounds = primitive
            .bounds()
            .intersect(&primitive.content_mask().bounds);

        if base_clipped_bounds.is_empty() {
            return;
        }

        // Preserve the primitive before transient `clip_stack` clamping and
        // `opacity_stack` modulation so cached inner views retain unmodulated
        // base primitives when an outer animated clip expands or opacity changes.
        self.paint_operations
            .push(PaintOperation::Primitive(primitive.clone()));

        let clipped_bounds = if let Some(clip) = self.clip_stack.last() {
            let mask = primitive.content_mask_mut();
            *mask = mask.intersect(clip);
            let clipped = primitive.bounds().intersect(&primitive.content_mask().bounds);
            if clipped.is_empty() {
                return;
            }
            clipped
        } else {
            base_clipped_bounds
        };

        if let Some(&opacity) = self.opacity_stack.last()
            && opacity < 1.0
        {
            primitive.apply_opacity(opacity);
        }

        let order = self
            .layer_stack
            .last()
            .copied()
            .unwrap_or_else(|| self.primitive_bounds.insert(clipped_bounds));
        match &mut primitive {
            Primitive::Shadow(shadow) => {
                shadow.order = order;
                self.shadows.push(*shadow);
            }
            Primitive::Quad(quad) => {
                quad.order = order;
                self.quads.push(*quad);
            }
            Primitive::Path(path) => {
                path.order = order;
                path.id = PathId(self.paths.len());
                self.paths.push(path.clone());
            }
            Primitive::Underline(underline) => {
                underline.order = order;
                self.underlines.push(*underline);
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.order = order;
                self.monochrome_sprites.push(*sprite);
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.order = order;
                self.subpixel_sprites.push(*sprite);
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.order = order;
                self.polychrome_sprites.push(*sprite);
            }
            Primitive::Surface(surface) => {
                surface.order = order;
                self.surfaces.push(surface.clone());
            }
        }
    }

    pub fn replay(&mut self, range: Range<usize>, prev_scene: &Scene) {
        self.replay_with_offset(range, prev_scene, Point::default(), None);
    }

    pub fn replay_with_offset(
        &mut self,
        range: Range<usize>,
        prev_scene: &Scene,
        delta: Point<ScaledPixels>,
        mask: Option<ContentMask<ScaledPixels>>,
    ) {
        let has_delta = delta.x.0 != 0.0 || delta.y.0 != 0.0;
        for operation in &prev_scene.paint_operations[range] {
            match operation {
                PaintOperation::Primitive(primitive) => {
                    let mut primitive = primitive.clone();
                    if has_delta {
                        primitive.translate(delta);
                    }
                    if let Some(clip) = mask {
                        let m = primitive.content_mask_mut();
                        *m = m.intersect(&clip);
                    }
                    self.push_primitive(primitive);
                }
                PaintOperation::StartLayer(bounds) => {
                    let mut bounds = *bounds;
                    if has_delta {
                        bounds.origin.x += delta.x;
                        bounds.origin.y += delta.y;
                    }
                    self.push_layer(bounds);
                }
                PaintOperation::EndLayer => self.pop_layer(),
                PaintOperation::StartClip(clip) => {
                    let mut clip = *clip;
                    if has_delta {
                        clip.bounds.origin.x += delta.x;
                        clip.bounds.origin.y += delta.y;
                    }
                    if let Some(outer) = mask {
                        clip = clip.intersect(&outer);
                    }
                    self.push_clip(clip);
                }
                PaintOperation::EndClip => self.pop_clip(),
                PaintOperation::StartOpacity(opacity) => self.push_opacity(*opacity),
                PaintOperation::EndOpacity => self.pop_opacity(),
            }
        }
    }

    pub fn finish(&mut self) {
        self.shadows.sort_by_key(|shadow| shadow.order);
        self.quads.sort_by_key(|quad| quad.order);
        self.paths.sort_by_key(|path| path.order);
        self.underlines.sort_by_key(|underline| underline.order);
        self.monochrome_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.tile_id));
        self.subpixel_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.tile_id));
        self.polychrome_sprites
            .sort_by_key(|sprite| (sprite.order, sprite.tile.tile_id));
        self.surfaces.sort_by_key(|surface| surface.order);
    }

    #[cfg_attr(
        all(
            any(target_os = "linux", target_os = "freebsd"),
            not(any(feature = "x11", feature = "wayland"))
        ),
        allow(dead_code)
    )]
    pub fn batches(&self) -> impl Iterator<Item = PrimitiveBatch> + '_ {
        BatchIterator {
            shadows_start: 0,
            shadows_iter: self.shadows.iter().peekable(),
            quads_start: 0,
            quads_iter: self.quads.iter().peekable(),
            paths_start: 0,
            paths_iter: self.paths.iter().peekable(),
            underlines_start: 0,
            underlines_iter: self.underlines.iter().peekable(),
            monochrome_sprites_start: 0,
            monochrome_sprites_iter: self.monochrome_sprites.iter().peekable(),
            subpixel_sprites_start: 0,
            subpixel_sprites_iter: self.subpixel_sprites.iter().peekable(),
            polychrome_sprites_start: 0,
            polychrome_sprites_iter: self.polychrome_sprites.iter().peekable(),
            surfaces_start: 0,
            surfaces_iter: self.surfaces.iter().peekable(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Default)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
pub(crate) enum PrimitiveKind {
    Shadow,
    #[default]
    Quad,
    Path,
    Underline,
    MonochromeSprite,
    SubpixelSprite,
    PolychromeSprite,
    Surface,
}

pub(crate) enum PaintOperation {
    Primitive(Primitive),
    StartLayer(Bounds<ScaledPixels>),
    EndLayer,
    StartClip(ContentMask<ScaledPixels>),
    EndClip,
    StartOpacity(f32),
    EndOpacity,
}

#[derive(Clone)]
#[expect(missing_docs)]
pub enum Primitive {
    Shadow(Shadow),
    Quad(Quad),
    Path(Path<ScaledPixels>),
    Underline(Underline),
    MonochromeSprite(MonochromeSprite),
    SubpixelSprite(SubpixelSprite),
    PolychromeSprite(PolychromeSprite),
    Surface(PaintSurface),
}

#[expect(missing_docs)]
impl Primitive {
    pub fn bounds(&self) -> &Bounds<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.bounds,
            Primitive::Quad(quad) => &quad.bounds,
            Primitive::Path(path) => &path.bounds,
            Primitive::Underline(underline) => &underline.bounds,
            Primitive::MonochromeSprite(sprite) => &sprite.bounds,
            Primitive::SubpixelSprite(sprite) => &sprite.bounds,
            Primitive::PolychromeSprite(sprite) => &sprite.bounds,
            Primitive::Surface(surface) => &surface.bounds,
        }
    }

    pub fn content_mask(&self) -> &ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &shadow.content_mask,
            Primitive::Quad(quad) => &quad.content_mask,
            Primitive::Path(path) => &path.content_mask,
            Primitive::Underline(underline) => &underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &sprite.content_mask,
            Primitive::Surface(surface) => &surface.content_mask,
        }
    }

    pub fn content_mask_mut(&mut self) -> &mut ContentMask<ScaledPixels> {
        match self {
            Primitive::Shadow(shadow) => &mut shadow.content_mask,
            Primitive::Quad(quad) => &mut quad.content_mask,
            Primitive::Path(path) => &mut path.content_mask,
            Primitive::Underline(underline) => &mut underline.content_mask,
            Primitive::MonochromeSprite(sprite) => &mut sprite.content_mask,
            Primitive::SubpixelSprite(sprite) => &mut sprite.content_mask,
            Primitive::PolychromeSprite(sprite) => &mut sprite.content_mask,
            Primitive::Surface(surface) => &mut surface.content_mask,
        }
    }

    pub(crate) fn translate(&mut self, delta: Point<ScaledPixels>) {
        let shift_bounds = |bounds: &mut Bounds<ScaledPixels>| {
            bounds.origin.x += delta.x;
            bounds.origin.y += delta.y;
        };
        let shift_point = |point: &mut Point<ScaledPixels>| {
            point.x += delta.x;
            point.y += delta.y;
        };
        let shift_transform = |transform: TransformationMatrix| -> TransformationMatrix {
            if transform == TransformationMatrix::unit() {
                return transform;
            }
            let m_t = TransformationMatrix {
                rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
                translation: [delta.x.0, delta.y.0],
            };
            let m_inv = TransformationMatrix {
                rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
                translation: [-delta.x.0, -delta.y.0],
            };
            m_t.compose(transform).compose(m_inv)
        };
        match self {
            Primitive::Shadow(shadow) => {
                shift_bounds(&mut shadow.bounds);
                shift_bounds(&mut shadow.element_bounds);
                shift_bounds(&mut shadow.content_mask.bounds);
            }
            Primitive::Quad(quad) => {
                shift_bounds(&mut quad.bounds);
                shift_bounds(&mut quad.content_mask.bounds);
            }
            Primitive::Path(path) => {
                shift_bounds(&mut path.bounds);
                shift_bounds(&mut path.content_mask.bounds);
                shift_point(&mut path.start);
                shift_point(&mut path.current);
                for vertex in &mut path.vertices {
                    shift_point(&mut vertex.xy_position);
                }
            }
            Primitive::Underline(underline) => {
                shift_bounds(&mut underline.bounds);
                shift_bounds(&mut underline.content_mask.bounds);
            }
            Primitive::MonochromeSprite(sprite) => {
                shift_bounds(&mut sprite.bounds);
                shift_bounds(&mut sprite.content_mask.bounds);
                sprite.transformation = shift_transform(sprite.transformation);
            }
            Primitive::SubpixelSprite(sprite) => {
                shift_bounds(&mut sprite.bounds);
                shift_bounds(&mut sprite.content_mask.bounds);
                sprite.transformation = shift_transform(sprite.transformation);
            }
            Primitive::PolychromeSprite(sprite) => {
                shift_bounds(&mut sprite.bounds);
                shift_bounds(&mut sprite.content_mask.bounds);
            }
            Primitive::Surface(surface) => {
                shift_bounds(&mut surface.bounds);
                shift_bounds(&mut surface.content_mask.bounds);
            }
        }
    }

    pub(crate) fn apply_opacity(&mut self, opacity: f32) {
        let factor = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        match self {
            Primitive::Shadow(shadow) => {
                shadow.color = shadow.color.opacity(factor);
            }
            Primitive::Quad(quad) => {
                quad.background = quad.background.opacity(factor);
                quad.border_color = quad.border_color.opacity(factor);
            }
            Primitive::Path(path) => {
                path.color = path.color.opacity(factor);
            }
            Primitive::Underline(underline) => {
                underline.color = underline.color.opacity(factor);
            }
            Primitive::MonochromeSprite(sprite) => {
                sprite.color = sprite.color.opacity(factor);
            }
            Primitive::SubpixelSprite(sprite) => {
                sprite.color = sprite.color.opacity(factor);
            }
            Primitive::PolychromeSprite(sprite) => {
                sprite.opacity *= factor;
            }
            Primitive::Surface(_) => {}
        }
    }
}

#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
struct BatchIterator<'a> {
    shadows_start: usize,
    shadows_iter: Peekable<slice::Iter<'a, Shadow>>,
    quads_start: usize,
    quads_iter: Peekable<slice::Iter<'a, Quad>>,
    paths_start: usize,
    paths_iter: Peekable<slice::Iter<'a, Path<ScaledPixels>>>,
    underlines_start: usize,
    underlines_iter: Peekable<slice::Iter<'a, Underline>>,
    monochrome_sprites_start: usize,
    monochrome_sprites_iter: Peekable<slice::Iter<'a, MonochromeSprite>>,
    subpixel_sprites_start: usize,
    subpixel_sprites_iter: Peekable<slice::Iter<'a, SubpixelSprite>>,
    polychrome_sprites_start: usize,
    polychrome_sprites_iter: Peekable<slice::Iter<'a, PolychromeSprite>>,
    surfaces_start: usize,
    surfaces_iter: Peekable<slice::Iter<'a, PaintSurface>>,
}

impl<'a> Iterator for BatchIterator<'a> {
    type Item = PrimitiveBatch;

    fn next(&mut self) -> Option<Self::Item> {
        let mut orders_and_kinds = [
            (
                self.shadows_iter.peek().map(|s| s.order),
                PrimitiveKind::Shadow,
            ),
            (self.quads_iter.peek().map(|q| q.order), PrimitiveKind::Quad),
            (self.paths_iter.peek().map(|q| q.order), PrimitiveKind::Path),
            (
                self.underlines_iter.peek().map(|u| u.order),
                PrimitiveKind::Underline,
            ),
            (
                self.monochrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::MonochromeSprite,
            ),
            (
                self.subpixel_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::SubpixelSprite,
            ),
            (
                self.polychrome_sprites_iter.peek().map(|s| s.order),
                PrimitiveKind::PolychromeSprite,
            ),
            (
                self.surfaces_iter.peek().map(|s| s.order),
                PrimitiveKind::Surface,
            ),
        ];
        orders_and_kinds.sort_by_key(|(order, kind)| (order.unwrap_or(u32::MAX), *kind));

        let first = orders_and_kinds[0];
        let second = orders_and_kinds[1];
        let (batch_kind, max_order_and_kind) = if first.0.is_some() {
            (first.1, (second.0.unwrap_or(u32::MAX), second.1))
        } else {
            return None;
        };

        match batch_kind {
            PrimitiveKind::Shadow => {
                let shadows_start = self.shadows_start;
                let mut shadows_end = shadows_start + 1;
                self.shadows_iter.next();
                while self
                    .shadows_iter
                    .next_if(|shadow| (shadow.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    shadows_end += 1;
                }
                self.shadows_start = shadows_end;
                Some(PrimitiveBatch::Shadows(shadows_start..shadows_end))
            }
            PrimitiveKind::Quad => {
                let quads_start = self.quads_start;
                let mut quads_end = quads_start + 1;
                self.quads_iter.next();
                while self
                    .quads_iter
                    .next_if(|quad| (quad.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    quads_end += 1;
                }
                self.quads_start = quads_end;
                Some(PrimitiveBatch::Quads(quads_start..quads_end))
            }
            PrimitiveKind::Path => {
                let paths_start = self.paths_start;
                let mut paths_end = paths_start + 1;
                self.paths_iter.next();
                while self
                    .paths_iter
                    .next_if(|path| (path.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    paths_end += 1;
                }
                self.paths_start = paths_end;
                Some(PrimitiveBatch::Paths(paths_start..paths_end))
            }
            PrimitiveKind::Underline => {
                let underlines_start = self.underlines_start;
                let mut underlines_end = underlines_start + 1;
                self.underlines_iter.next();
                while self
                    .underlines_iter
                    .next_if(|underline| (underline.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    underlines_end += 1;
                }
                self.underlines_start = underlines_end;
                Some(PrimitiveBatch::Underlines(underlines_start..underlines_end))
            }
            PrimitiveKind::MonochromeSprite => {
                let texture_id = self.monochrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.monochrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.monochrome_sprites_iter.next();
                while self
                    .monochrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.monochrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::MonochromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::SubpixelSprite => {
                let texture_id = self.subpixel_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.subpixel_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.subpixel_sprites_iter.next();
                while self
                    .subpixel_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.subpixel_sprites_start = sprites_end;
                Some(PrimitiveBatch::SubpixelSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::PolychromeSprite => {
                let texture_id = self.polychrome_sprites_iter.peek().unwrap().tile.texture_id;
                let sprites_start = self.polychrome_sprites_start;
                let mut sprites_end = sprites_start + 1;
                self.polychrome_sprites_iter.next();
                while self
                    .polychrome_sprites_iter
                    .next_if(|sprite| {
                        (sprite.order, batch_kind) < max_order_and_kind
                            && sprite.tile.texture_id == texture_id
                    })
                    .is_some()
                {
                    sprites_end += 1;
                }
                self.polychrome_sprites_start = sprites_end;
                Some(PrimitiveBatch::PolychromeSprites {
                    texture_id,
                    range: sprites_start..sprites_end,
                })
            }
            PrimitiveKind::Surface => {
                let surfaces_start = self.surfaces_start;
                let mut surfaces_end = surfaces_start + 1;
                self.surfaces_iter.next();
                while self
                    .surfaces_iter
                    .next_if(|surface| (surface.order, batch_kind) < max_order_and_kind)
                    .is_some()
                {
                    surfaces_end += 1;
                }
                self.surfaces_start = surfaces_end;
                Some(PrimitiveBatch::Surfaces(surfaces_start..surfaces_end))
            }
        }
    }
}

#[derive(Debug)]
#[cfg_attr(
    all(
        any(target_os = "linux", target_os = "freebsd"),
        not(any(feature = "x11", feature = "wayland"))
    ),
    allow(dead_code)
)]
#[allow(missing_docs)]
pub enum PrimitiveBatch {
    Shadows(Range<usize>),
    Quads(Range<usize>),
    Paths(Range<usize>),
    Underlines(Range<usize>),
    MonochromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    SubpixelSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    PolychromeSprites {
        texture_id: AtlasTextureId,
        range: Range<usize>,
    },
    Surfaces(Range<usize>),
}

impl PrimitiveBatch {
    #[expect(missing_docs)]
    pub fn label(&self) -> String {
        match self {
            Self::Shadows(range) => format!("shadows ({})", range.len()),
            Self::Quads(range) => format!("quads ({})", range.len()),
            Self::Paths(range) => format!("paths ({})", range.len()),
            Self::Underlines(range) => format!("underlines ({})", range.len()),
            Self::MonochromeSprites { texture_id, range } => {
                format!(
                    "monochrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::SubpixelSprites { texture_id, range } => {
                format!(
                    "subpixel sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::PolychromeSprites { texture_id, range } => {
                format!(
                    "polychrome sprites ({}) on atlas {}",
                    range.len(),
                    texture_id.index
                )
            }
            Self::Surfaces(range) => format!("surfaces ({})", range.len()),
        }
    }
}

#[derive(Default, Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Quad {
    pub order: DrawOrder,
    pub border_style: BorderStyle,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub background: Background,
    pub border_color: Hsla,
    pub corner_radii: Corners<ScaledPixels>,
    pub border_widths: Edges<ScaledPixels>,
}

impl From<Quad> for Primitive {
    fn from(quad: Quad) -> Self {
        Primitive::Quad(quad)
    }
}

#[derive(Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Underline {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub thickness: ScaledPixels,
    pub wavy: PaddedBool32,
}

impl From<Underline> for Primitive {
    fn from(underline: Underline) -> Self {
        Primitive::Underline(underline)
    }
}

#[derive(Debug, Copy, Clone)]
#[repr(C)]
#[expect(missing_docs)]
pub struct Shadow {
    pub order: DrawOrder,
    pub blur_radius: ScaledPixels,
    pub bounds: Bounds<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub element_bounds: Bounds<ScaledPixels>,
    pub element_corner_radii: Corners<ScaledPixels>,
    /// 0 = drop shadow (rendered outside the element), 1 = inset shadow (rendered inside).
    pub inset: u32,
    pub pad: u32, // align to 8 bytes
}

impl From<Shadow> for Primitive {
    fn from(shadow: Shadow) -> Self {
        Primitive::Shadow(shadow)
    }
}

/// The style of a border.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[repr(C)]
pub enum BorderStyle {
    /// A solid border.
    #[default]
    Solid = 0,
    /// A dashed border.
    Dashed = 1,
}

/// A data type representing a 2 dimensional transformation that can be applied to an element.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct TransformationMatrix {
    /// 2x2 matrix containing rotation and scale,
    /// stored row-major
    pub rotation_scale: [[f32; 2]; 2],
    /// translation vector
    pub translation: [f32; 2],
}

impl Eq for TransformationMatrix {}

impl TransformationMatrix {
    /// The unit matrix, has no effect.
    pub fn unit() -> Self {
        Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [0.0, 0.0],
        }
    }

    /// Move the origin by a given point
    pub fn translate(mut self, point: Point<ScaledPixels>) -> Self {
        self.compose(Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [point.x.0, point.y.0],
        })
    }

    /// Clockwise rotation in radians around the origin
    pub fn rotate(self, angle: Radians) -> Self {
        self.compose(Self {
            rotation_scale: [
                [angle.0.cos(), -angle.0.sin()],
                [angle.0.sin(), angle.0.cos()],
            ],
            translation: [0.0, 0.0],
        })
    }

    /// Scale around the origin
    pub fn scale(self, size: Size<f32>) -> Self {
        self.compose(Self {
            rotation_scale: [[size.width, 0.0], [0.0, size.height]],
            translation: [0.0, 0.0],
        })
    }

    /// Perform matrix multiplication with another transformation
    /// to produce a new transformation that is the result of
    /// applying both transformations: first, `other`, then `self`.
    #[inline]
    pub fn compose(self, other: TransformationMatrix) -> TransformationMatrix {
        if other == Self::unit() {
            return self;
        }
        // Perform matrix multiplication
        TransformationMatrix {
            rotation_scale: [
                [
                    self.rotation_scale[0][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][0],
                    self.rotation_scale[0][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[0][1] * other.rotation_scale[1][1],
                ],
                [
                    self.rotation_scale[1][0] * other.rotation_scale[0][0]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][0],
                    self.rotation_scale[1][0] * other.rotation_scale[0][1]
                        + self.rotation_scale[1][1] * other.rotation_scale[1][1],
                ],
            ],
            translation: [
                self.translation[0]
                    + self.rotation_scale[0][0] * other.translation[0]
                    + self.rotation_scale[0][1] * other.translation[1],
                self.translation[1]
                    + self.rotation_scale[1][0] * other.translation[0]
                    + self.rotation_scale[1][1] * other.translation[1],
            ],
        }
    }

    /// Apply transformation to a point, mainly useful for debugging
    pub fn apply(&self, point: Point<Pixels>) -> Point<Pixels> {
        let input = [point.x.0, point.y.0];
        let mut output = self.translation;
        for (i, output_cell) in output.iter_mut().enumerate() {
            for (k, input_cell) in input.iter().enumerate() {
                *output_cell += self.rotation_scale[i][k] * *input_cell;
            }
        }
        Point::new(output[0].into(), output[1].into())
    }
}

impl Default for TransformationMatrix {
    fn default() -> Self {
        Self::unit()
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub pad: u32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub tile: AtlasTile,
    pub transformation: TransformationMatrix,
}

impl From<MonochromeSprite> for Primitive {
    fn from(sprite: MonochromeSprite) -> Self {
        Primitive::MonochromeSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct SubpixelSprite {
    pub order: DrawOrder,
    pub pad: u32, // align to 8 bytes
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub color: Hsla,
    pub tile: AtlasTile,
    pub transformation: TransformationMatrix,
}

impl From<SubpixelSprite> for Primitive {
    fn from(sprite: SubpixelSprite) -> Self {
        Primitive::SubpixelSprite(sprite)
    }
}

#[derive(Copy, Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub nearest_neighbor: PaddedBool32,
    pub grayscale: PaddedBool32,
    pub opacity: f32,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    pub corner_radii: Corners<ScaledPixels>,
    pub tile: AtlasTile,
}

impl From<PolychromeSprite> for Primitive {
    fn from(sprite: PolychromeSprite) -> Self {
        Primitive::PolychromeSprite(sprite)
    }
}

#[derive(Clone)]
#[allow(missing_docs)]
pub struct PaintSurface {
    pub order: DrawOrder,
    pub bounds: Bounds<ScaledPixels>,
    pub content_mask: ContentMask<ScaledPixels>,
    #[cfg(target_os = "macos")]
    pub image_buffer: core_video::pixel_buffer::CVPixelBuffer,
    /// Type-erased GPU texture (`Arc<wgpu::Texture>`). Ported from gpui-ce
    /// ([#39](https://github.com/gpui-ce/gpui-ce/commit/6d043b22e477)).
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub texture: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    pub texture_size: Size<crate::DevicePixels>,
}

impl std::fmt::Debug for PaintSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("PaintSurface");
        debug
            .field("order", &self.order)
            .field("bounds", &self.bounds)
            .field("content_mask", &self.content_mask);
        #[cfg(target_os = "macos")]
        debug.field("image_buffer", &self.image_buffer);
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        debug.field("texture_size", &self.texture_size);
        debug.finish_non_exhaustive()
    }
}

impl From<PaintSurface> for Primitive {
    fn from(surface: PaintSurface) -> Self {
        Primitive::Surface(surface)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[expect(missing_docs)]
pub struct PathId(pub usize);

/// A line made up of a series of vertices and control points.
#[derive(Clone, Debug)]
#[expect(missing_docs)]
pub struct Path<P: Clone + Debug + Default + PartialEq> {
    pub id: PathId,
    pub order: DrawOrder,
    pub bounds: Bounds<P>,
    pub content_mask: ContentMask<P>,
    pub vertices: Vec<PathVertex<P>>,
    pub color: Background,
    start: Point<P>,
    current: Point<P>,
    contour_count: usize,
}

impl Path<Pixels> {
    /// Create a new path with the given starting point.
    pub fn new(start: Point<Pixels>) -> Self {
        Self {
            id: PathId(0),
            order: DrawOrder::default(),
            vertices: Vec::new(),
            start,
            current: start,
            bounds: Bounds {
                origin: start,
                size: Default::default(),
            },
            content_mask: Default::default(),
            color: Default::default(),
            contour_count: 0,
        }
    }

    /// Scale this path by the given factor.
    pub fn scale(&self, factor: f32) -> Path<ScaledPixels> {
        Path {
            id: self.id,
            order: self.order,
            bounds: self.bounds.scale(factor),
            content_mask: self.content_mask.scale(factor),
            vertices: self
                .vertices
                .iter()
                .map(|vertex| vertex.scale(factor))
                .collect(),
            start: self.start.map(|start| start.scale(factor)),
            current: self.current.scale(factor),
            contour_count: self.contour_count,
            color: self.color,
        }
    }

    /// Move the start, current point to the given point.
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        self.start = to;
        self.current = to;
    }

    /// Draw a straight line from the current point to the given point.
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }
        self.current = to;
    }

    /// Draw a curve from the current point to the given point, using the given control point.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        self.contour_count += 1;
        if self.contour_count > 1 {
            self.push_triangle(
                (self.start, self.current, to),
                (point(0., 1.), point(0., 1.), point(0., 1.)),
            );
        }

        self.push_triangle(
            (self.current, ctrl, to),
            (point(0., 0.), point(0.5, 0.), point(1., 1.)),
        );
        self.current = to;
    }

    /// Push a triangle to the Path.
    pub fn push_triangle(
        &mut self,
        xy: (Point<Pixels>, Point<Pixels>, Point<Pixels>),
        st: (Point<f32>, Point<f32>, Point<f32>),
    ) {
        self.bounds = self
            .bounds
            .union(&Bounds {
                origin: xy.0,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.1,
                size: Default::default(),
            })
            .union(&Bounds {
                origin: xy.2,
                size: Default::default(),
            });

        self.vertices.push(PathVertex {
            xy_position: xy.0,
            st_position: st.0,
            content_mask: Default::default(),
        });
        self.vertices.push(PathVertex {
            xy_position: xy.1,
            st_position: st.1,
            content_mask: Default::default(),
        });
        self.vertices.push(PathVertex {
            xy_position: xy.2,
            st_position: st.2,
            content_mask: Default::default(),
        });
    }
}

impl<T> Path<T>
where
    T: Clone + Debug + Default + PartialEq + PartialOrd + Add<T, Output = T> + Sub<Output = T>,
{
    #[allow(unused)]
    #[expect(missing_docs)]
    pub fn clipped_bounds(&self) -> Bounds<T> {
        self.bounds.intersect(&self.content_mask.bounds)
    }
}

impl From<Path<ScaledPixels>> for Primitive {
    fn from(path: Path<ScaledPixels>) -> Self {
        Primitive::Path(path)
    }
}

#[derive(Clone, Debug)]
#[repr(C)]
#[expect(missing_docs)]
pub struct PathVertex<P: Clone + Debug + Default + PartialEq> {
    pub xy_position: Point<P>,
    pub st_position: Point<f32>,
    pub content_mask: ContentMask<P>,
}

#[expect(missing_docs)]
impl PathVertex<Pixels> {
    pub fn scale(&self, factor: f32) -> PathVertex<ScaledPixels> {
        PathVertex {
            xy_position: self.xy_position.scale(factor),
            st_position: self.st_position,
            content_mask: self.content_mask.scale(factor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AtlasTextureKind, DevicePixels, TileId, px, size};

    #[test]
    fn element_scale_around_and_compose() {
        let id = ElementScale::around(1.0, 1.0, point(px(100.0), px(200.0)));
        assert!(id.is_identity());

        let s = ElementScale::around(0.95, 0.95, point(px(200.0), px(150.0)));
        assert!(!s.is_identity());
        let b = s.apply_bounds(Bounds::new(point(px(100.0), px(100.0)), size(px(200.0), px(100.0))));
        assert!((b.origin.x.0 - 105.0).abs() < 1e-4);
        assert!((b.origin.y.0 - 102.5).abs() < 1e-4);
        assert!((b.size.width.0 - 190.0).abs() < 1e-4);
        assert!((b.size.height.0 - 95.0).abs() < 1e-4);

        // Center point stays fixed.
        let center = s.apply_point(point(px(200.0), px(150.0)));
        assert!((center.x.0 - 200.0).abs() < 1e-4);
        assert!((center.y.0 - 150.0).abs() < 1e-4);

        // Composition matches sequential application.
        let inner = ElementScale::around(0.5, 0.8, point(px(40.0), px(60.0)));
        let composed = s.compose(inner);
        let p = point(px(80.0), px(120.0));
        let seq = s.apply_point(inner.apply_point(p));
        let cmp = composed.apply_point(p);
        assert!((seq.x.0 - cmp.x.0).abs() < 1e-4);
        assert!((seq.y.0 - cmp.y.0).abs() < 1e-4);
    }

    #[test]
    fn scene_scales_primitives_around_origin() {
        let mut scene = Scene::default();
        let mask = ContentMask {
            bounds: Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                size(ScaledPixels(1000.0), ScaledPixels(1000.0)),
            ),
        };
        let scale = ElementScale::around(0.5, 0.5, point(px(100.0), px(100.0))).to_scaled(2.0);
        scene.push_scale(scale);

        scene.insert_primitive(Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds: Bounds::new(
                point(ScaledPixels(100.0), ScaledPixels(100.0)),
                size(ScaledPixels(200.0), ScaledPixels(200.0)),
            ),
            content_mask: mask.clone(),
            background: Hsla::white().into(),
            border_color: Hsla::black(),
            corner_radii: Corners::all(ScaledPixels(16.0)),
            border_widths: Edges::all(ScaledPixels(4.0)),
        });

        let tile = AtlasTile {
            texture_id: AtlasTextureId {
                index: 0,
                kind: AtlasTextureKind::Monochrome,
            },
            tile_id: TileId(1),
            padding: 0,
            bounds: Bounds::new(
                point(DevicePixels(0), DevicePixels(0)),
                size(DevicePixels(16), DevicePixels(16)),
            ),
        };
        scene.insert_primitive(MonochromeSprite {
            order: 0,
            pad: 0,
            bounds: Bounds::new(
                point(ScaledPixels(200.0), ScaledPixels(200.0)),
                size(ScaledPixels(40.0), ScaledPixels(20.0)),
            ),
            content_mask: mask,
            color: Hsla::black(),
            tile,
            transformation: TransformationMatrix::unit(),
        });

        scene.pop_scale();

        assert_eq!(scene.quads.len(), 1);
        let q = &scene.quads[0];
        // Origin in ScaledPixels (factor 2.0) is (200, 200).
        // Quad (100..300) scaled by 0.5 around 200 -> (150..250), size 100x100.
        assert!((q.bounds.origin.x.0 - 150.0).abs() < 1e-4);
        assert!((q.bounds.origin.y.0 - 150.0).abs() < 1e-4);
        assert!((q.bounds.size.width.0 - 100.0).abs() < 1e-4);
        assert!((q.bounds.size.height.0 - 100.0).abs() < 1e-4);
        assert!((q.corner_radii.top_left.0 - 8.0).abs() < 1e-4);
        assert!((q.border_widths.top.0 - 2.0).abs() < 1e-4);

        assert_eq!(scene.monochrome_sprites.len(), 1);
        let s = &scene.monochrome_sprites[0];
        // Sprite at pivot (200, 200) keeps origin (200, 200) and halves size to (20, 10).
        assert!((s.bounds.origin.x.0 - 200.0).abs() < 1e-4);
        assert!((s.bounds.origin.y.0 - 200.0).abs() < 1e-4);
        assert!((s.bounds.size.width.0 - 20.0).abs() < 1e-4);
        assert!((s.bounds.size.height.0 - 10.0).abs() < 1e-4);
    }

    #[test]
    fn scene_dynamic_opacity_stack_modulates_all_primitives_and_replays_cleanly() {
        let mask = ContentMask {
            bounds: Bounds::new(
                point(ScaledPixels(0.0), ScaledPixels(0.0)),
                size(ScaledPixels(1000.0), ScaledPixels(1000.0)),
            ),
        };
        let bounds = Bounds::new(
            point(ScaledPixels(10.0), ScaledPixels(10.0)),
            size(ScaledPixels(100.0), ScaledPixels(40.0)),
        );
        let tile = AtlasTile {
            texture_id: AtlasTextureId {
                index: 0,
                kind: AtlasTextureKind::Monochrome,
            },
            tile_id: TileId(1),
            padding: 0,
            bounds: Bounds::new(
                point(DevicePixels(0), DevicePixels(0)),
                size(DevicePixels(16), DevicePixels(16)),
            ),
        };

        let mut frame0 = Scene::default();
        // Outer ancestor transient opacity = 0.2 (e.g. animation frame 0).
        frame0.push_opacity(0.2);
        let cached_start = frame0.len();

        frame0.insert_primitive(Shadow {
            order: 0,
            blur_radius: ScaledPixels(4.0),
            bounds,
            corner_radii: Corners::default(),
            content_mask: mask,
            color: Hsla {
                h: 0.0,
                s: 0.0,
                l: 0.0,
                a: 0.8,
            },
            element_bounds: bounds,
            element_corner_radii: Corners::default(),
            inset: 0,
            pad: 0,
        });
        frame0.insert_primitive(Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: mask,
            background: Hsla::white().into(),
            border_color: Hsla {
                h: 0.0,
                s: 1.0,
                l: 0.5,
                a: 0.5,
            },
            corner_radii: Corners::default(),
            border_widths: Edges::all(ScaledPixels(2.0)),
        });
        let mut path = Path::new(point(px(10.0), px(10.0)));
        path.line_to(point(px(50.0), px(10.0)));
        path.line_to(point(px(50.0), px(50.0)));
        path.content_mask = ContentMask {
            bounds: Bounds::new(point(px(0.0), px(0.0)), size(px(500.0), px(500.0))),
        };
        path.color = Hsla::white().into();
        frame0.insert_primitive(path.scale(2.0));
        frame0.insert_primitive(Underline {
            order: 0,
            pad: 0,
            bounds,
            content_mask: mask,
            color: Hsla::white(),
            thickness: ScaledPixels(2.0),
            wavy: false.into(),
        });
        frame0.insert_primitive(MonochromeSprite {
            order: 0,
            pad: 0,
            bounds,
            content_mask: mask,
            color: Hsla::white(),
            tile,
            transformation: TransformationMatrix::unit(),
        });
        frame0.insert_primitive(SubpixelSprite {
            order: 0,
            pad: 0,
            bounds,
            content_mask: mask,
            color: Hsla::white(),
            tile,
            transformation: TransformationMatrix::unit(),
        });
        frame0.insert_primitive(PolychromeSprite {
            order: 0,
            nearest_neighbor: false.into(),
            grayscale: false.into(),
            opacity: 1.0,
            bounds,
            content_mask: mask,
            corner_radii: Corners::default(),
            tile,
        });

        // Nested opacity inside the cached range (e.g. a dimmed row at 0.5).
        frame0.push_opacity(0.5);
        frame0.insert_primitive(Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: mask,
            background: Hsla::white().into(),
            border_color: Hsla::transparent_black(),
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        });
        frame0.pop_opacity();

        let cached_end = frame0.len();
        frame0.pop_opacity();

        // Frame 0: outer 0.2 applied to all primitives, inner nested quad gets 0.2 * 0.5 = 0.1.
        assert!((frame0.shadows[0].color.a - 0.16).abs() < 1e-5);
        assert!((frame0.quads[0].background.as_solid().unwrap().a - 0.2).abs() < 1e-5);
        assert!((frame0.quads[0].border_color.a - 0.1).abs() < 1e-5);
        assert!((frame0.paths[0].color.as_solid().unwrap().a - 0.2).abs() < 1e-5);
        assert!((frame0.underlines[0].color.a - 0.2).abs() < 1e-5);
        assert!((frame0.monochrome_sprites[0].color.a - 0.2).abs() < 1e-5);
        assert!((frame0.subpixel_sprites[0].color.a - 0.2).abs() < 1e-5);
        assert!((frame0.polychrome_sprites[0].opacity - 0.2).abs() < 1e-5);
        assert!((frame0.quads[1].background.as_solid().unwrap().a - 0.1).abs() < 1e-5);

        // Frame 1: replay cached range with outer opacity = 0.8 -> NO baking from frame 0!
        let mut frame1 = Scene::default();
        frame1.push_opacity(0.8);
        let replay_start = frame1.len();
        frame1.replay(cached_start..cached_end, &frame0);
        let replay_end = frame1.len();
        frame1.pop_opacity();
        assert_eq!(replay_end - replay_start, cached_end - cached_start);
        assert!((frame1.shadows[0].color.a - 0.64).abs() < 1e-5);
        assert!((frame1.quads[0].background.as_solid().unwrap().a - 0.8).abs() < 1e-5);
        assert!((frame1.quads[0].border_color.a - 0.4).abs() < 1e-5);
        assert!((frame1.paths[0].color.as_solid().unwrap().a - 0.8).abs() < 1e-5);
        assert!((frame1.underlines[0].color.a - 0.8).abs() < 1e-5);
        assert!((frame1.monochrome_sprites[0].color.a - 0.8).abs() < 1e-5);
        assert!((frame1.subpixel_sprites[0].color.a - 0.8).abs() < 1e-5);
        assert!((frame1.polychrome_sprites[0].opacity - 0.8).abs() < 1e-5);
        assert!((frame1.quads[1].background.as_solid().unwrap().a - 0.4).abs() < 1e-5);

        // Frame 2: replay from frame1 with outer opacity = 0.0 (exit animation).
        let mut frame2 = Scene::default();
        frame2.push_opacity(0.0);
        let r2_start = frame2.len();
        frame2.replay(replay_start..replay_end, &frame1);
        let r2_end = frame2.len();
        frame2.pop_opacity();
        assert_eq!(frame2.shadows[0].color.a, 0.0);
        assert_eq!(frame2.quads[0].background.as_solid().unwrap().a, 0.0);
        assert_eq!(frame2.quads[0].border_color.a, 0.0);
        assert_eq!(frame2.paths[0].color.as_solid().unwrap().a, 0.0);
        assert_eq!(frame2.underlines[0].color.a, 0.0);
        assert_eq!(frame2.monochrome_sprites[0].color.a, 0.0);
        assert_eq!(frame2.subpixel_sprites[0].color.a, 0.0);
        assert_eq!(frame2.polychrome_sprites[0].opacity, 0.0);
        assert_eq!(frame2.quads[1].background.as_solid().unwrap().a, 0.0);

        // Frame 3: replay from frame2 (which rendered at 0.0!) back to full 1.0 opacity.
        let mut frame3 = Scene::default();
        frame3.replay(r2_start..r2_end, &frame2);
        assert!((frame3.shadows[0].color.a - 0.8).abs() < 1e-5);
        assert!((frame3.quads[0].background.as_solid().unwrap().a - 1.0).abs() < 1e-5);
        assert!((frame3.quads[0].border_color.a - 0.5).abs() < 1e-5);
        assert!((frame3.paths[0].color.as_solid().unwrap().a - 1.0).abs() < 1e-5);
        assert!((frame3.underlines[0].color.a - 1.0).abs() < 1e-5);
        assert!((frame3.monochrome_sprites[0].color.a - 1.0).abs() < 1e-5);
        assert!((frame3.subpixel_sprites[0].color.a - 1.0).abs() < 1e-5);
        assert!((frame3.polychrome_sprites[0].opacity - 1.0).abs() < 1e-5);
        assert!((frame3.quads[1].background.as_solid().unwrap().a - 0.5).abs() < 1e-5);

        // Clamping: out-of-range and NaN opacity are safely clamped to [0.0, 1.0].
        let mut clamped = Scene::default();
        clamped.push_opacity(-0.5);
        clamped.replay(r2_start..r2_end, &frame2);
        clamped.pop_opacity();
        assert_eq!(clamped.quads[0].background.as_solid().unwrap().a, 0.0);

        let mut clamped_hi = Scene::default();
        clamped_hi.push_opacity(2.5);
        clamped_hi.replay(r2_start..r2_end, &frame2);
        clamped_hi.pop_opacity();
        assert!((clamped_hi.quads[0].background.as_solid().unwrap().a - 1.0).abs() < 1e-5);

        let mut clamped_nan = Scene::default();
        clamped_nan.push_opacity(f32::NAN);
        clamped_nan.replay(r2_start..r2_end, &frame2);
        clamped_nan.pop_opacity();
        assert!((clamped_nan.quads[0].background.as_solid().unwrap().a - 1.0).abs() < 1e-5);
    }
}
