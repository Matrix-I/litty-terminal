void mainImage(out vec4 fragColor, in vec2 fragCoord) {
    vec2 uv = fragCoord / iResolution.xy;
    float s = 0.85 + 0.15 * sin(fragCoord.y * 1.5 + iTime * 4.0);
    vec4 c = texture(iChannel0, uv);
    // Darken the color only: scaling alpha too would let the desktop show
    // through an opaque window.
    fragColor = vec4(c.rgb * s, c.a);
}
