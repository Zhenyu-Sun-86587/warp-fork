#include <metal_stdlib>

using namespace metal;

#include "shader_types.h"

constant float EPSILON = 0.00001;

// Vertex shader outputs and fragment shader inputs
struct RectFragmentData
{
    float4 position [[position]];
    float2 pixel_position [[pixel_position]];
    float2 rect_origin;
    float2 rect_size;
    float2 rect_center;
    float2 rect_corner;
    float border_top;
    float border_right;
    float border_bottom;
    float border_left;
    float corner_radius_top_left;
    float corner_radius_top_right;
    float corner_radius_bottom_left;
    float corner_radius_bottom_right;
    float2 background_start;
    float2 background_end;
    float4 background_start_color;
    float4 background_end_color;
    float2 border_start;
    float2 border_end;
    float4 border_start_color;
    float4 border_end_color;
    float2 texture_coordinate;
    bool is_icon;
    float4 icon_color;
    float2 drop_shadow_offsets;
    float4 drop_shadow_color;
    float drop_shadow_sigma;
    float drop_shadow_padding_factor;
    float dash_length;
    float2 gap_lengths;
};

struct GlyphFragmentData
{
    float4 position [[position]];
    float2 rect_center;
    float2 rect_corner;
    float2 texture_coordinate;
    float fade_alpha;
    float4 color;
    bool is_emoji;
};


float distance_from_rect(vector_float2 pixel_pos, vector_float2 rect_center, vector_float2 rect_corner, float corner_radius) {
    vector_float2 p = pixel_pos - rect_center;
    vector_float2 q = abs(p) - rect_corner + corner_radius;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - corner_radius;
}

float4 derive_color(float2 pixel_pos, float2 start, float2 end, float4 start_color, float4 end_color) {
    float2 adjusted_end = end - start;
    float h = dot(pixel_pos - start, adjusted_end) / dot(adjusted_end, adjusted_end);
    return mix(start_color, end_color, h);
}

vertex RectFragmentData
rect_vertex_shader(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant float2 *vertices [[buffer(0)]],
    constant PerRectUniforms *glyph_uniforms [[buffer(1)]],
    constant Uniforms *uniforms [[buffer(2)]])
{
    const constant PerRectUniforms *rect = &glyph_uniforms[instance_id];

    float2 pixel_pos = vertices[vertex_id] * rect->size + rect->origin;
    float2 device_pos = pixel_pos / uniforms->viewport_size * float2(2.0, -2.0) + float2(-1.0, 1.0);

    RectFragmentData out;
    out.position = float4(device_pos, 0.0, 1.0);
    out.pixel_position = pixel_pos;
    out.rect_origin = rect->origin;
    out.rect_size = rect->size;
    out.rect_corner = rect->size / 2.0;
    out.rect_center = rect->origin + out.rect_corner;
    out.border_top = rect->border_top;
    out.border_right = rect->border_right;
    out.border_bottom = rect->border_bottom;
    out.border_left = rect->border_left;
    out.corner_radius_top_left = rect->corner_radius_top_left;
    out.corner_radius_top_right = rect->corner_radius_top_right;
    out.corner_radius_bottom_left = rect->corner_radius_bottom_left;
    out.corner_radius_bottom_right = rect->corner_radius_bottom_right;
    out.background_start = rect->background_start * rect->size + rect->origin;
    out.background_end = rect->background_end * rect->size + rect->origin;
    out.background_start_color = rect->background_start_color;
    out.background_end_color = rect->background_end_color;
    out.border_start = rect->border_start * rect->size + rect->origin;
    out.border_end = rect->border_end * rect->size + rect->origin;
    out.border_start_color = rect->border_start_color;
    out.border_end_color = rect->border_end_color;
    out.texture_coordinate = vertices[vertex_id];
    out.is_icon = rect->is_icon;
    out.icon_color = rect->icon_color;
    out.drop_shadow_offsets = rect->drop_shadow_offsets;
    out.drop_shadow_color = rect->drop_shadow_color;
    out.drop_shadow_sigma = rect->drop_shadow_sigma;
    out.drop_shadow_padding_factor = rect->drop_shadow_padding_factor;
    out.dash_length = rect->dash_length;
    out.gap_lengths = rect->gap_lengths;
    return out;
}

// Drop shadow code *heavily* inspired by this post:
// http://madebyevan.com/shaders/fast-rounded-rectangle-shadows/

// A standard gaussian function, used for weighting samples
float gaussian(float x, float sigma) {
  const float pi = 3.141592653589793;
  return exp(-(x * x) / (2.0 * sigma * sigma)) / (sqrt(2.0 * pi) * sigma);
}

// This approximates the error function, needed for the gaussian integral
float2 erf(float2 x) {
  float2 s = sign(x), a = abs(x);
  x = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
  x *= x;
  return s - s / (x * x);
}

// Return the blurred mask along the x dimension
float roundedBoxShadowX(float x, float y, float sigma, float corner, float2 halfSize) {
  float delta = min(halfSize.y - corner - abs(y), 0.0);
  float curved = halfSize.x - corner + sqrt(max(0.0, corner * corner - delta * delta));
  float2 integral = 0.5 + 0.5 * erf((x + float2(-curved, curved)) * (sqrt(0.5) / sigma));
  return integral.y - integral.x;
}

// Return the mask for the shadow of a box from lower to upper
float roundedBoxShadow(float2 lower, float2 upper, float2 point, float sigma, float corner) {
  // Center everything to make the math easier
  float2 center = (lower + upper) * 0.5;
  float2 halfSize = (upper - lower) * 0.5;
  point -= center;

  // The signal is only non-zero in a limited range, so don't waste samples
  float low = point.y - halfSize.y;
  float high = point.y + halfSize.y;
  float start = clamp(-3.0 * sigma, low, high);
  float end = clamp(3.0 * sigma, low, high);

  // Accumulate samples (we can get away with surprisingly few samples)
  float step = (end - start) / 4.0;
  float y = start + step * 0.5;
  float value = 0.0;
  for (int i = 0; i < 4; i++) {
    value += roundedBoxShadowX(point.x, point.y - y, sigma, corner, halfSize) * gaussian(y, sigma) * step;
    y += step;
  }

  return value;
}

fragment float4 rect_fragment_shader(
    RectFragmentData in [[stage_in]],
    constant Uniforms *uniforms [[buffer(0)]])
{
    float outer_distance;
    float inner_distance;
    // There are actually two different radii at play here - the inner
    // (background) and outer (shape) radii.  The inner radius is equal to the
    // outer radius minus the border width, in order for the two curves to
    // maintain a constant distance from each other.
    float outer_corner_radius;
    float inner_corner_radius;

    // Length along the perimeter of (rounded) rectangle, starting from top left.
    float length_along = 0.;
    float2 pos_from_origin = in.position.xy - in.rect_origin;

    float2 border_inner_corner = in.rect_corner;
    if (in.position.y >= in.rect_center.y) {
        // Bottom half
        border_inner_corner.y -= in.border_bottom;
        if (in.position.x >= in.rect_center.x) {
            // Bottom right quadrant
            border_inner_corner.x -= in.border_right;
            outer_corner_radius = in.corner_radius_bottom_right;
            inner_corner_radius = max(0.0, outer_corner_radius - in.border_bottom);
        } else {
            // Bottom left quadrant
            border_inner_corner.x -= in.border_left;
            outer_corner_radius = in.corner_radius_bottom_left;
            inner_corner_radius = max(0.0, outer_corner_radius - in.border_bottom);
        }
    } else {
        // Top half
        border_inner_corner.y -= in.border_top;
        if (in.position.x >= in.rect_center.x) {
            // Top right quadrant
            border_inner_corner.x -= in.border_right;
            outer_corner_radius = in.corner_radius_top_right;
            inner_corner_radius = max(0.0, outer_corner_radius - in.border_top);
        } else {
            // Top left quadrant
            border_inner_corner.x -= in.border_left;
            outer_corner_radius = in.corner_radius_top_left;
            inner_corner_radius = max(0.0, outer_corner_radius - in.border_top);
        }
    }

    float2 rect_bottom_right = in.rect_origin + in.rect_size;

    outer_distance = distance_from_rect(in.position.xy, in.rect_center, in.rect_corner, outer_corner_radius);
    inner_distance = distance_from_rect(in.position.xy, in.rect_center, border_inner_corner, inner_corner_radius);

    float4 color;
    if (in.drop_shadow_sigma > 0) {
        color = in.drop_shadow_color;
        // When we are rendering a drop shadow we need to pass in the positions
        // of the original rect, so we figure them out from the padding.
        // Note we subtract twice the padding, because the padding is specified
        // in terms of padding on a single side.
        float2 shadowed_rect_origin = in.rect_origin + in.drop_shadow_padding_factor;
        float2 shadowed_rect_size = in.rect_size - 2 * in.drop_shadow_padding_factor;
        color.a *= roundedBoxShadow(
                    shadowed_rect_origin,
                    shadowed_rect_origin + shadowed_rect_size,
                    in.pixel_position,
                    in.drop_shadow_sigma,
                    outer_corner_radius);
    } else {
        // Solid fill case (not a drop shadow)
        float4 background_color = derive_color(in.position.xy, in.background_start, in.background_end, in.background_start_color, in.background_end_color);
        float4 border_color = derive_color(in.position.xy, in.border_start, in.border_end, in.border_start_color, in.border_end_color);

        // Adjust the opacity of the border color based on where the pixel lies
        // between the background and the border.
        border_color.a *= saturate(inner_distance + 0.5);

        // Force the alpha value to 0 (fully transparent) if the pixel is
        // outside the border.
        //
        // When we are outside the border, outer_distance is a larger positive
        // value than inner_distance.  When we are inside the border itself,
        // outer_distance is negative and inner_distance is positive.  When we
        // are inside the inner border edge, outer_distance is more negative
        // than inner_distance.
        border_color.a *= inner_distance > outer_distance;

        // Masks for pixels outside of inner rectangle or on border
        bool is_horizontal_border = (in.position.y <= in.rect_origin.y + in.border_top) || (in.position.y >= rect_bottom_right.y - in.border_bottom);
        bool is_vertical_border = (in.position.x <= in.rect_origin.x + in.border_left) || (in.position.x >= rect_bottom_right.x - in.border_right);

        // Get length along the dash and gap segment and determine if pixel is in dash or gap
        float length_on_dash_and_gap_segment_x = fmod(pos_from_origin.x, in.dash_length + in.gap_lengths.x);
        float length_on_dash_and_gap_segment_y = fmod(pos_from_origin.y, in.dash_length + in.gap_lengths.y);
        bool is_horizontal_dash = is_horizontal_border && (length_on_dash_and_gap_segment_x < in.dash_length);
        bool is_vertical_dash = is_vertical_border && (length_on_dash_and_gap_segment_y < in.dash_length);

        // Mask out any gaps in the border
        border_color.a *= in.dash_length <= 0 || (is_horizontal_dash || is_vertical_dash);

        // Perform proper alpha blending on the two colors, avoiding a
        // divide-by-zero if both colors are fully transparent.
        //
        // See formula for "over" compositing here: https://en.wikipedia.org/wiki/Alpha_compositing#Alpha_blending
        float alpha = border_color.a + background_color.a * (1.0 - border_color.a);
        color.rgb = (border_color.rgb * border_color.a + background_color.rgb * background_color.a * (1.0 - border_color.a)) / (alpha + EPSILON);
        color.a = alpha;
    }

    // If there's a corner radius we need to do some anti aliasing to smooth out the rounded corner effect.
    if (outer_corner_radius > 0) {
        color.a *= 1.0 - saturate(outer_distance + 0.5);
    }

    return color;
}

fragment float4 image_fragment_shader(
    RectFragmentData in [[stage_in]],
    texture2d<half> color_texture [[ texture(0) ]])
{
    constexpr sampler texture_sampler (mag_filter::linear,
                                       min_filter::linear);

    // Sample the texture to obtain a color
    const half4 color_sample = color_texture.sample(texture_sampler, in.texture_coordinate);

    float4 color;
    // If the image is an icon, use the provided icon_color instead of sampling from texture
    if (in.is_icon) {
        vector_float4 in_color = in.icon_color;
        in_color.a *= color_sample.r;
        color = float4(in_color);
    } else {
        color = float4(color_sample);
        color.a *= in.icon_color.a;
    }

    float outer_corner_radius;

    if (in.position.y >= in.rect_center.y) {
        // Bottom half
        if (in.position.x >= in.rect_center.x) {
            // Bottom right quadrant
            outer_corner_radius = in.corner_radius_bottom_right;
        } else {
            // Bottom left quadrant
            outer_corner_radius = in.corner_radius_bottom_left;
        }
    } else {
        // Top half
        if (in.position.x >= in.rect_center.x) {
            // Top right quadrant
            outer_corner_radius = in.corner_radius_top_right;
        } else {
            // Top left quadrant
            outer_corner_radius = in.corner_radius_top_left;
        }
    }

    float outer_distance = distance_from_rect(in.position.xy, in.rect_center, in.rect_corner, outer_corner_radius);

    // If there's a corner radius we need to do some anti aliasing to smooth out the rounded corner effect.
    if (outer_corner_radius > 0) {
        color.a *= 1.0 - saturate(outer_distance + 0.5);
    }
    return color;
}

vertex GlyphFragmentData
glyph_vertex_shader(
        uint vertex_id [[vertex_id]],
        uint instance_id [[instance_id]],
        constant vector_float2 *vertices [[buffer(0)]],
        const device PerGlyphUniforms *glyph_uniforms [[buffer(1)]],
        constant Uniforms *uniforms [[buffer(2)]])
{
    const device PerGlyphUniforms *glyph = &glyph_uniforms[instance_id];

    float2 pixel_pos = vertices[vertex_id] * glyph->size + glyph->origin;
    // Use floor here to vertically align the glyph to the pixel grid.
    // If it's not aligned to the grid, the fragment shader will do its
    // own interpolation, which makes it so we don't use the anti-aliasing
    // from core text, which is what we want.  We don't force the glyph to a
    // horizontal pixel position because we rasterize the glyph at multiple
    // subpixel positions, and so the very slight linear interpolation here
    // won't produce a fuzzy glyph, just a correctly-positioned one.
    pixel_pos = float2(pixel_pos.x, floor(pixel_pos.y));

    // Evaluating the glyphs fade effect. Note that the fade may go in two different directions:
    // - Right to left (default) - where the opaque side is on the right, and transparent on the left
    //   (in this case, the start_fade < end_fade; start is where the fade is transparent)
    // - Left to right - where the opaque side is on the left, and it fades towards the right side.
    //   In this case, start_fade > end_fade, and the opaque side is on the left (end_fade).
    // To clarify: fade_start is ALWAYS where the fade is transparent, and fade_end is ALWAYS where
    // the opaque part is, this is reflected in how we compute width, dist, and alpha.
    float fade_width = fabs(glyph->fade_end - glyph->fade_start);
    float fade_dist = pixel_pos.x - fmin(glyph->fade_start, glyph->fade_end);

    float fade_alpha;
    if (glyph->fade_end < glyph->fade_start) { // left-to-right case
      fade_alpha = fade_dist / fade_width;
    } else { // right-to-left case
      fade_alpha = 1 - fade_dist / fade_width;
    }

    vector_float2 device_pos = pixel_pos / uniforms->viewport_size * vector_float2(2.0, -2.0) + vector_float2(-1.0, 1.0);

    vector_float2 texture_coordinate  = vector_float2(glyph->uv_left, glyph->uv_top) + vertices[vertex_id] * vector_float2(glyph->uv_width, glyph->uv_height);

    GlyphFragmentData out;
    out.position = vector_float4(device_pos, 0.0, 1.0);
    out.rect_corner = glyph->size / 2.0;
    out.rect_center = glyph->origin + out.rect_corner;
    out.texture_coordinate = texture_coordinate;
    out.fade_alpha = fade_alpha;
    out.color = glyph->color;
    out.is_emoji = glyph->is_emoji;
    return out;
}

fragment float4 glyph_fragment_shader(
    GlyphFragmentData in [[stage_in]],
    texture2d<half> color_texture [[ texture(0) ]]
) {
    // Sample the texture to obtain a color.
    constexpr sampler texture_sampler (mag_filter::linear, min_filter::linear);
    const float4 color_sample = float4(color_texture.sample(texture_sampler, in.texture_coordinate));
    // Use the input color for non-emoji, and the sampled color for emoji.
    float4 color = mix(in.color, color_sample, float(in.is_emoji));
    // Multiply alpha by the sampled color's red channel for non-emoji.
    color.a *= max(color_sample.r, float(in.is_emoji));
    // Apply the fade.
    color.a *= saturate(in.fade_alpha);
    return color;
}

struct FullscreenQuadData
{
    float4 position [[position]];
    float2 uv;
};

vertex FullscreenQuadData
fullscreen_quad_vertex_shader(
    uint vertex_id [[vertex_id]],
    constant float2 *vertices [[buffer(0)]])
{
    float2 uv = vertices[vertex_id];
    float2 ndc = uv * float2(2.0, -2.0) + float2(-1.0, 1.0);
    FullscreenQuadData out;
    out.position = float4(ndc, 0.0, 1.0);
    out.uv = uv;
    return out;
}

fragment float4 kawase_blur_fragment_shader(
    FullscreenQuadData in [[stage_in]],
    texture2d<float> source_texture [[texture(0)]],
    constant BlurUniforms *blur [[buffer(0)]])
{
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    float2 center_uv = in.uv * blur->uv_scale;
    float2 d = blur->texel_size * blur->offset;
    float2 uv_min = blur->uv_min;
    float2 uv_max = blur->uv_max;
    float4 sum = source_texture.sample(s, clamp(center_uv, uv_min, uv_max)) * 0.20;
    sum += source_texture.sample(s, clamp(center_uv + float2(-d.x, -d.y), uv_min, uv_max)) * 0.20;
    sum += source_texture.sample(s, clamp(center_uv + float2(d.x, -d.y), uv_min, uv_max)) * 0.20;
    sum += source_texture.sample(s, clamp(center_uv + float2(-d.x, d.y), uv_min, uv_max)) * 0.20;
    sum += source_texture.sample(s, clamp(center_uv + float2(d.x, d.y), uv_min, uv_max)) * 0.20;
    return sum;
}

fragment float4 present_texture_fragment_shader(
    FullscreenQuadData in [[stage_in]],
    texture2d<float> source_texture [[texture(0)]])
{
    constexpr sampler s(mag_filter::nearest, min_filter::nearest, address::clamp_to_edge);
    return source_texture.sample(s, in.uv);
}

struct GlassFragmentData
{
    float4 position [[position]];
    float2 rect_center;
    float2 rect_corner;
    float corner_radius_top_left;
    float corner_radius_top_right;
    float corner_radius_bottom_left;
    float corner_radius_bottom_right;
    float4 tint_color;
    float refraction_width;
    float refraction_strength;
    float specular_intensity;
    float is_dark;
    float2 roi_origin;
    float2 backdrop_inv_size;
    float2 backdrop_uv_min;
    float2 backdrop_uv_max;
    float2 blur_uv_scale;
    float2 blur_uv_min;
    float2 blur_uv_max;
};

static float corner_radius_for_quadrant(
    float2 pos,
    float2 center,
    float tl,
    float tr,
    float bl,
    float br)
{
    if (pos.y >= center.y) {
        return (pos.x >= center.x) ? br : bl;
    }
    return (pos.x >= center.x) ? tr : tl;
}

struct RoundedRectSdfSample
{
    float dist;
    float2 normal;
};

static RoundedRectSdfSample rounded_rect_sdf_and_normal(
    float2 pos,
    float2 center,
    float2 half_size,
    float tl,
    float tr,
    float bl,
    float br)
{
    float2 p = pos - center;
    float r = corner_radius_for_quadrant(pos, center, tl, tr, bl, br);
    float2 q = abs(p) - half_size + r;
    float dist = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;

    float2 s = float2(p.x >= 0.0 ? 1.0 : -1.0, p.y >= 0.0 ? 1.0 : -1.0);
    float2 n;
    if (q.x > 0.0 && q.y > 0.0) {
        n = s * normalize(q);
    } else if (q.x > q.y) {
        n = float2(s.x, 0.0);
    } else {
        n = float2(0.0, s.y);
    }

    return RoundedRectSdfSample { dist, n };
}

vertex GlassFragmentData
liquid_glass_vertex_shader(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant float2 *vertices [[buffer(0)]],
    constant PerGlassRectUniforms *glass_uniforms [[buffer(1)]],
    constant Uniforms *uniforms [[buffer(2)]])
{
    const constant PerGlassRectUniforms *rect = &glass_uniforms[instance_id];
    float2 pixel_pos = vertices[vertex_id] * rect->size + rect->origin;
    float2 device_pos = pixel_pos / uniforms->viewport_size * float2(2.0, -2.0) + float2(-1.0, 1.0);

    GlassFragmentData out;
    out.position = float4(device_pos, 0.0, 1.0);
    out.rect_corner = rect->size * 0.5;
    out.rect_center = rect->origin + out.rect_corner;
    out.corner_radius_top_left = rect->corner_radius_top_left;
    out.corner_radius_top_right = rect->corner_radius_top_right;
    out.corner_radius_bottom_left = rect->corner_radius_bottom_left;
    out.corner_radius_bottom_right = rect->corner_radius_bottom_right;
    out.tint_color = rect->tint_color;
    out.refraction_width = rect->refraction_width;
    out.refraction_strength = rect->refraction_strength;
    out.specular_intensity = rect->specular_intensity;
    out.is_dark = rect->is_dark;
    out.roi_origin = rect->roi_origin;
    out.backdrop_inv_size = rect->backdrop_inv_size;
    out.backdrop_uv_min = rect->backdrop_uv_min;
    out.backdrop_uv_max = rect->backdrop_uv_max;
    out.blur_uv_scale = rect->blur_uv_scale;
    out.blur_uv_min = rect->blur_uv_min;
    out.blur_uv_max = rect->blur_uv_max;
    return out;
}

fragment float4 liquid_glass_fragment_shader(
    GlassFragmentData in [[stage_in]],
    texture2d<float> backdrop_texture [[texture(0)]],
    texture2d<float> blur_texture [[texture(1)]])
{
    constexpr sampler s(mag_filter::linear, min_filter::linear, address::clamp_to_edge);
    RoundedRectSdfSample sdf = rounded_rect_sdf_and_normal(
        in.position.xy,
        in.rect_center,
        in.rect_corner,
        in.corner_radius_top_left,
        in.corner_radius_top_right,
        in.corner_radius_bottom_left,
        in.corner_radius_bottom_right);

    float aa = 1.0 - saturate(sdf.dist + 0.5);
    if (aa <= 0.0) {
        discard_fragment();
    }

    float2 normal = sdf.normal;
    float inset_depth = max(0.0, -sdf.dist);
    float rim_t = saturate(1.0 - inset_depth / max(in.refraction_width, 1.0));
    float lens_curve = rim_t * rim_t * (3.0 - 2.0 * rim_t);
    float2 local_px = in.position.xy - in.roi_origin;
    float2 refract_px = -normal * (in.refraction_strength * lens_curve);

    float2 blur_uv = clamp(
        (local_px + refract_px * 0.55) * in.blur_uv_scale,
        in.blur_uv_min,
        in.blur_uv_max);
    float4 blur_sample = blur_texture.sample(s, blur_uv);
    float4 refracted = blur_sample;
    if (rim_t > 0.001) {
        // Chromatic dispersion only along the curved glass bevel; skip 3 full-res fetches in the
        // frosted interior where `rim_clarity == 0`.
        float2 uv_r = clamp(
            (local_px + refract_px * 0.90) * in.backdrop_inv_size,
            in.backdrop_uv_min,
            in.backdrop_uv_max);
        float2 uv_g = clamp(
            (local_px + refract_px * 1.00) * in.backdrop_inv_size,
            in.backdrop_uv_min,
            in.backdrop_uv_max);
        float2 uv_b = clamp(
            (local_px + refract_px * 1.10) * in.backdrop_inv_size,
            in.backdrop_uv_min,
            in.backdrop_uv_max);
        float4 sharp_r = backdrop_texture.sample(s, uv_r);
        float4 sharp_g = backdrop_texture.sample(s, uv_g);
        float4 sharp_b = backdrop_texture.sample(s, uv_b);
        float4 sharp_sample = float4(sharp_r.r, sharp_g.g, sharp_b.b, sharp_g.a);
        float rim_clarity = pow(rim_t, 1.45) * 0.68;
        refracted = mix(blur_sample, sharp_sample, rim_clarity);
    }

    // Gentle vibrancy boost on un-premultiplied refracted color.
    if (refracted.a > 0.001) {
        float3 unpremul = refracted.rgb / refracted.a;
        float luma = dot(unpremul, float3(0.2126, 0.7152, 0.0722));
        float3 vibrant = saturate(mix(float3(luma), unpremul, 1.16));
        refracted.rgb = vibrant * refracted.a;
    }

    // Porter-Duff source-over of the glass tint over the premultiplied refracted backdrop.
    float tint_a = in.tint_color.a;
    float3 out_rgb = in.tint_color.rgb * tint_a + refracted.rgb * (1.0 - tint_a);
    float out_a = tint_a + refracted.a * (1.0 - tint_a);

    // Directional Fresnel specular highlight mimicking macOS Liquid Glass edge lensing.
    if (rim_t > 0.001 || inset_depth < 14.0) {
        float2 light_dir = normalize(float2(-0.68, -0.73));
        float rim_band = exp(-inset_depth * 0.36);
        float primary_spec = pow(saturate(dot(normal, light_dir)), 1.5);
        float counter_spec = pow(saturate(dot(normal, -light_dir)), 2.2) * 0.42;
        float inner_sheen = pow(rim_t, 3.0) * 0.14;
        float spec_weight =
            (rim_band * (0.16 + primary_spec * 0.68 + counter_spec) + inner_sheen) *
            in.specular_intensity;

        float3 spec_color = mix(float3(1.0, 1.0, 1.0), float3(0.84, 0.91, 1.0), in.is_dark);
        out_rgb = saturate(out_rgb + spec_color * spec_weight * 0.48);
        out_a = saturate(max(out_a, spec_weight * 0.45));
    }

    if (aa < 0.999) {
        float2 orig_uv = clamp(
            local_px * in.backdrop_inv_size,
            in.backdrop_uv_min,
            in.backdrop_uv_max);
        float4 orig = backdrop_texture.sample(s, orig_uv);
        return float4(mix(orig.rgb, out_rgb, aa), mix(orig.a, out_a, aa));
    }
    return float4(out_rgb, out_a);
}

struct SpecularRimFragmentData
{
    float4 position [[position]];
    float2 rect_center;
    float2 rect_corner;
    float corner_radius_top_left;
    float corner_radius_top_right;
    float corner_radius_bottom_left;
    float corner_radius_bottom_right;
    float4 highlight_color;
    float4 outer_hairline_color;
    float rim_width;
    float intensity;
    float corner_boost;
    float hairline_width;
};

// Procedural 4-strip hollow perimeter mesh (24 vertices = 8 non-overlapping triangles) so the GPU
// skips rasterizing the massive empty interior of full-window and full-pane specular rims.
vertex SpecularRimFragmentData
specular_rim_vertex_shader(
    uint vertex_id [[vertex_id]],
    uint instance_id [[instance_id]],
    constant PerSpecularRimUniforms *rim_uniforms [[buffer(0)]],
    constant Uniforms *uniforms [[buffer(1)]])
{
    const constant PerSpecularRimUniforms *rim = &rim_uniforms[instance_id];
    float r_max = max(
        max(rim->corner_radius_top_left, rim->corner_radius_top_right),
        max(rim->corner_radius_bottom_left, rim->corner_radius_bottom_right));
    float band = max(r_max, rim->hairline_width + rim->rim_width + 2.0) + 1.0;

    float w = rim->size.x;
    float h = rim->size.y;
    float top_h = min(band, h * 0.5);
    float bot_y = max(top_h, h - band);
    float left_w = min(band, w * 0.5);
    float right_x = max(left_w, w - band);

    uint strip = vertex_id / 6;
    uint corner = vertex_id % 6;
    float x0 = 0.0;
    float y0 = 0.0;
    float x1 = w;
    float y1 = top_h;
    if (strip == 1) {
        y0 = bot_y;
        y1 = h;
    } else if (strip == 2) {
        x0 = 0.0;
        x1 = left_w;
        y0 = top_h;
        y1 = bot_y;
    } else if (strip == 3) {
        x0 = right_x;
        x1 = w;
        y0 = top_h;
        y1 = bot_y;
    }

    float2 local_pos;
    if (corner == 0) {
        local_pos = float2(x0, y0);
    } else if (corner == 1 || corner == 5) {
        local_pos = float2(x1, y0);
    } else if (corner == 2 || corner == 3) {
        local_pos = float2(x0, y1);
    } else {
        local_pos = float2(x1, y1);
    }

    float2 pixel_pos = rim->origin + local_pos;
    float2 device_pos = pixel_pos / uniforms->viewport_size * float2(2.0, -2.0) + float2(-1.0, 1.0);

    SpecularRimFragmentData out;
    out.position = float4(device_pos, 0.0, 1.0);
    out.rect_corner = rim->size * 0.5;
    out.rect_center = rim->origin + out.rect_corner;
    out.corner_radius_top_left = rim->corner_radius_top_left;
    out.corner_radius_top_right = rim->corner_radius_top_right;
    out.corner_radius_bottom_left = rim->corner_radius_bottom_left;
    out.corner_radius_bottom_right = rim->corner_radius_bottom_right;
    out.highlight_color = rim->highlight_color;
    out.outer_hairline_color = rim->outer_hairline_color;
    out.rim_width = rim->rim_width;
    out.intensity = rim->intensity;
    out.corner_boost = rim->corner_boost;
    out.hairline_width = rim->hairline_width;
    return out;
}

fragment float4 specular_rim_fragment_shader(SpecularRimFragmentData in [[stage_in]])
{
    float2 pos = in.position.xy;
    RoundedRectSdfSample sdf = rounded_rect_sdf_and_normal(
        pos,
        in.rect_center,
        in.rect_corner,
        in.corner_radius_top_left,
        in.corner_radius_top_right,
        in.corner_radius_bottom_left,
        in.corner_radius_bottom_right);

    float inset = -sdf.dist;
    float outer_aa = 1.0 - saturate(sdf.dist + 0.5);
    float max_band = in.hairline_width + in.rim_width + 1.5;
    if (outer_aa <= 0.0 || inset > max_band) {
        discard_fragment();
    }

    float2 n = sdf.normal;
    float2 p = pos - in.rect_center;

    // `corner_arc` peaks at 1.0 on the 45-degree apex of any rounded corner and vanishes smoothly
    // to 0.0 along straight edges.
    float corner_arc = 2.0 * abs(n.x) * abs(n.y);
    float2 u = p / max(in.rect_corner, float2(1.0));

    float2 light_tl = normalize(float2(-0.68, -0.73));
    float2 light_br = -light_tl;
    float n_tl = saturate(dot(n, light_tl));
    float n_br = saturate(dot(n, light_br));
    float tl_prox = saturate(0.5 * (-u.x - u.y));
    float br_prox = saturate(0.5 * (u.x + u.y));

    float tl_edge = pow(n_tl, 1.8) * (0.28 + 0.72 * pow(tl_prox, 1.15));
    float tl_corner = corner_arc * pow(n_tl, 2.2) * in.corner_boost;

    float br_edge = pow(n_br, 2.0) * (0.22 + 0.78 * pow(br_prox, 1.35)) * 0.78;
    float br_corner = corner_arc * pow(n_br, 2.2) * in.corner_boost * 0.80;

    float top_fill = saturate(-n.y) * 0.16;
    float off_corner_glint = corner_arc * (1.0 - max(n_tl, n_br)) * in.corner_boost * 0.28;
    float base_rim = 0.15;

    float light_factor = saturate(
        (base_rim + top_fill + tl_edge * 0.58 + br_edge * 0.52 + tl_corner + br_corner + off_corner_glint) *
        in.intensity);

    float hairline_mask = 0.0;
    if (in.hairline_width > 0.0 && in.outer_hairline_color.a > 0.0) {
        hairline_mask = 1.0 - smoothstep(
            max(0.0, in.hairline_width - 0.5),
            in.hairline_width + 0.75,
            inset);
    }
    float h_a = in.outer_hairline_color.a * hairline_mask;
    float3 h_rgb = in.outer_hairline_color.rgb;

    float spec_start = in.hairline_width;
    float spec_end = spec_start + in.rim_width;
    float spec_enter = (spec_start > 0.0)
        ? smoothstep(max(0.0, spec_start - 0.6), spec_start + 0.6, inset)
        : 1.0;
    float spec_exit = 1.0 - smoothstep(max(spec_start, spec_end - 1.0), spec_end + 0.5, inset);
    float spec_mask = spec_enter * spec_exit;

    float s_a = in.highlight_color.a * light_factor * spec_mask;
    float3 s_rgb = in.highlight_color.rgb;

    float out_a = s_a + h_a * (1.0 - s_a);
    float3 out_rgb = (s_rgb * s_a + h_rgb * h_a * (1.0 - s_a)) / (out_a + EPSILON);
    out_a *= outer_aa;
    if (out_a <= 0.0005) {
        discard_fragment();
    }

    return float4(out_rgb, out_a);
}
