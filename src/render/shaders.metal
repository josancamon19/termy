// What the GPU does with the rectangles and the glyphs of a frame. Compiled when
// Termy starts.

#include <metal_stdlib>
using namespace metal;

// A rectangle of one color: the bytes of `Rect` in frame.rs.
struct Rect {
    short2 origin;
    ushort2 size;
    uchar4 color;
};

// A glyph: the bytes of `Quad` in frame.rs.
struct Quad {
    short2 origin;
    ushort2 size;
    ushort2 texel;
    uchar4 color;
    uint kind;
};

// One corner of a rectangle or a glyph, and what the pixels between its corners
// get.
struct Corner {
    float4 position [[position]];
    // Red, green, blue and alpha from 0 to 1. The color is not yet multiplied
    // by its alpha.
    float4 color [[flat]];
    // Where in its atlas the texel of this pixel is.
    float2 texel;
    uint kind [[flat]];
};

// The corners of a strip of two triangles: top left, top right, bottom left,
// bottom right, each as 0 or 1 across and down.
static float2 corner(uint vertex_id) {
    return float2(vertex_id & 1, vertex_id >> 1);
}

// From pixels counted from the target's top left corner to where Metal counts
// from: the middle of a target 2 wide and 2 high, upwards.
static float4 place(float2 pixel, float2 target) {
    return float4(pixel.x / target.x * 2.0 - 1.0, 1.0 - pixel.y / target.y * 2.0, 0.0, 1.0);
}

vertex Corner vs_rect(uint vertex_id [[vertex_id]],
                      uint instance_id [[instance_id]],
                      const device Rect *rects [[buffer(0)]],
                      constant float2 &target [[buffer(1)]]) {
    Rect rect = rects[instance_id];
    Corner out;
    out.position = place(float2(rect.origin) + corner(vertex_id) * float2(rect.size), target);
    out.color = float4(rect.color) / 255.0;
    out.texel = float2(0.0);
    out.kind = 0;
    return out;
}

vertex Corner vs_glyph(uint vertex_id [[vertex_id]],
                       uint instance_id [[instance_id]],
                       const device Quad *quads [[buffer(0)]],
                       constant float2 &target [[buffer(1)]]) {
    Quad quad = quads[instance_id];
    float2 across = corner(vertex_id) * float2(quad.size);
    Corner out;
    out.position = place(float2(quad.origin) + across, target);
    out.color = float4(quad.color) / 255.0;
    out.texel = float2(quad.texel) + across;
    out.kind = quad.kind;
    return out;
}

// Every color leaves here multiplied by its alpha: that is how both pipelines
// blend.
fragment float4 fs_rect(Corner in [[stage_in]]) {
    return float4(in.color.rgb * in.color.a, in.color.a);
}

// What `atlas` holds at `at`: nothing where the atlas ends.
static float4 held(texture2d<float> atlas, float2 at) {
    uint2 texel = uint2(at);
    if (texel.x >= atlas.get_width() || texel.y >= atlas.get_height()) {
        return float4(0.0);
    }
    return atlas.read(texel);
}

fragment float4 fs_glyph(Corner in [[stage_in]],
                         texture2d<float> masks [[texture(0)]],
                         texture2d<float> colors [[texture(1)]]) {
    if (in.kind == 1) {
        // A picture in colors of its own, already multiplied by its alpha.
        return held(colors, in.texel) * in.color.a;
    }
    // A mask: how much of the text color the pixel gets.
    float cover = held(masks, in.texel).r * in.color.a;
    return float4(in.color.rgb * cover, cover);
}
