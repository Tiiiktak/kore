/// Metal shading language source for the terminal renderer.
///
/// Compiled at runtime with `makeLibrary(source:)` so the package needs no
/// resource bundle or metal toolchain step on either platform. Struct layouts
/// mirror `KoreRectInstance`, `KoreGlyphInstance` and `KoreRenderUniforms`.
enum KoreShaderSource {
    static let source = #"""
#include <metal_stdlib>
using namespace metal;

constant uint RECT_SOLID = 0u;
constant uint RECT_CURLY = 1u;
constant uint RECT_DOTTED = 2u;
constant uint RECT_DASHED = 3u;

constant uint GLYPH_COLOR = 1u;

constant uint FLAG_CURSOR_BLOCK = 1u;
constant uint FLAG_CURSOR_WIDE = 2u;

struct Uniforms {
    float2 viewport_size;
    float2 cell_size;
    float2 grid_offset;
    ushort2 cursor_cell;
    uchar4 cursor_text_color;
    uint flags;
    float stroke_thickness;
};

struct RectInstance {
    float2 origin;
    float2 size;
    uchar4 color;
    uint mode;
};

struct GlyphInstance {
    ushort2 atlas_origin;
    ushort2 atlas_size;
    short2 offset;
    ushort2 cell;
    uchar4 color;
    uint flags;
};

// Triangle strip corners: (0,0) (1,0) (0,1) (1,1).
static float2 quad_corner(uint vid) {
    return float2(float(vid & 1u), float((vid >> 1) & 1u));
}

static float4 to_clip(float2 pixel, float2 viewport) {
    float2 ndc = pixel / viewport * 2.0f - 1.0f;
    return float4(ndc.x, -ndc.y, 0.0f, 1.0f);
}

static float4 premultiplied(uchar4 c) {
    float4 color = float4(c) / 255.0f;
    return float4(color.rgb * color.a, color.a);
}

struct RectOut {
    float4 position [[position]];
    float4 color [[flat]];
    uint mode [[flat]];
    float2 origin [[flat]];
    float2 size [[flat]];
    float2 params [[flat]];
};

vertex RectOut rect_vertex(uint vid [[vertex_id]],
                           uint iid [[instance_id]],
                           constant RectInstance *instances [[buffer(0)]],
                           constant Uniforms &u [[buffer(1)]]) {
    RectInstance rect = instances[iid];
    float2 origin = rect.origin + u.grid_offset;
    float2 pixel = origin + rect.size * quad_corner(vid);
    RectOut out;
    out.position = to_clip(pixel, u.viewport_size);
    out.color = premultiplied(rect.color);
    out.mode = rect.mode;
    out.origin = origin;
    out.size = rect.size;
    out.params = float2(u.cell_size.x, u.stroke_thickness);
    return out;
}

fragment float4 rect_fragment(RectOut in [[stage_in]]) {
    float2 local = in.position.xy - in.origin;
    float thickness = max(in.params.y, 1.0f);
    switch (in.mode) {
    case RECT_DOTTED: {
        // Square dots one stroke wide with equal gaps. Phase is measured
        // from the run start, which is always a cell boundary.
        float period = thickness * 2.0f;
        return fmod(local.x, period) < thickness ? in.color : float4(0.0f);
    }
    case RECT_DASHED: {
        float period = max(in.params.x, 2.0f);
        float phase = fmod(local.x, period);
        return (phase >= period * 0.125f && phase < period * 0.875f) ? in.color : float4(0.0f);
    }
    case RECT_CURLY: {
        // One sine period per cell, drawn as a stroke of uniform thickness
        // (distance corrected for slope) with a one-pixel AA ramp.
        float period = max(in.params.x, 1.0f);
        float half_t = thickness * 0.5f;
        float amplitude = max((in.size.y - thickness) * 0.5f, 0.0f);
        float k = 2.0f * M_PI_F / period;
        float center = half_t + amplitude + amplitude * cos(local.x * k);
        float slope = -amplitude * k * sin(local.x * k);
        float dist = fabs(local.y - center) * rsqrt(1.0f + slope * slope);
        return in.color * clamp(half_t + 0.5f - dist, 0.0f, 1.0f);
    }
    case RECT_SOLID:
    default:
        return in.color;
    }
}

struct GlyphOut {
    float4 position [[position]];
    float2 tex_coord;
    float4 color [[flat]];
    float4 cursor_color [[flat]];
    uint flags [[flat]];
};

vertex GlyphOut glyph_vertex(uint vid [[vertex_id]],
                             uint iid [[instance_id]],
                             constant GlyphInstance *instances [[buffer(0)]],
                             constant Uniforms &u [[buffer(1)]]) {
    GlyphInstance glyph = instances[iid];
    float2 corner = quad_corner(vid);
    float2 size = float2(glyph.atlas_size);
    float2 pixel = u.grid_offset + u.cell_size * float2(glyph.cell) + float2(glyph.offset) + size * corner;
    GlyphOut out;
    out.position = to_clip(pixel, u.viewport_size);
    out.tex_coord = float2(glyph.atlas_origin) + size * corner;
    out.color = premultiplied(glyph.color);
    out.cursor_color = (u.flags & FLAG_CURSOR_BLOCK) != 0u ? premultiplied(u.cursor_text_color) : out.color;
    out.flags = glyph.flags;
    return out;
}

static bool on_block_cursor(float2 position, constant Uniforms &u) {
    if ((u.flags & FLAG_CURSOR_BLOCK) == 0u) { return false; }
    float2 origin = u.grid_offset + u.cell_size * float2(u.cursor_cell);
    float cols = (u.flags & FLAG_CURSOR_WIDE) != 0u ? 2.0f : 1.0f;
    float2 end = origin + u.cell_size * float2(cols, 1.0f);
    return all(position >= origin) && all(position < end);
}

fragment float4 glyph_fragment(GlyphOut in [[stage_in]],
                               texture2d<float> coverage_atlas [[texture(0)]],
                               texture2d<float> color_atlas [[texture(1)]],
                               constant Uniforms &u [[buffer(1)]]) {
    constexpr sampler s(coord::pixel, address::clamp_to_edge, filter::nearest);
    if ((in.flags & GLYPH_COLOR) != 0u) {
        // Colour glyphs are premultiplied RGBA and keep their own colours,
        // even on the cursor.
        return color_atlas.sample(s, in.tex_coord);
    }
    float coverage = coverage_atlas.sample(s, in.tex_coord).r;
    float4 color = on_block_cursor(in.position.xy, u) ? in.cursor_color : in.color;
    return color * coverage;
}
"""#
}
