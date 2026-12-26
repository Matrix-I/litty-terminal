//! `custom-shader`: Ghostty / Shadertoy-style post-processing passes.
//!
//! The cell pass renders into an offscreen texture instead of the window; each
//! shader then runs as a full-screen pass that samples the previous result as
//! `iChannel0` (`mainImage(out vec4 fragColor, in vec2 fragCoord)`), and the
//! last pass draws to the window. Textures are stored bottom row first, so
//! Shadertoy's bottom-left `fragCoord` and `texture(iChannel0, uv)` agree.
//!
//! The shader is GLSL on both platforms; naga translates it in a process of
//! its own (see `render::translator`).
//!
//! Animation (`iTime`) means a redraw per frame; it only runs while a shader
//! uses `iTime` / `iFrame` and `custom-shader-animation` allows it.

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use crate::render::backend::{CommandEncoder, Device, ObjPtr, Queue, Texture, TextureFormat};
use crate::render::translator::{self, Failure};

/// Marks where the user's shader starts in the wrapped GLSL, so that compile
/// errors can name the line in the user's file.
pub(crate) const USER_START: &str = "/*__LITTY_USER_START__*/";
pub(crate) const USER_END: &str = "/*__LITTY_USER_END__*/";

/// Uniforms every pass sees (64 bytes, matches the push constant block of
/// `GLSL_PRELUDE`).
#[repr(C)]
#[derive(Copy, Clone, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Globals {
    resolution: [f32; 4],
    mouse: [f32; 4],
    date: [f32; 4],
    time: f32,
    time_delta: f32,
    frame: i32,
    /// 1 when this pass draws to the window (flip `fragCoord` to bottom-left).
    to_screen: u32,
}

const _: () = assert!(std::mem::size_of::<Globals>() == 64);

/// Uniforms and `iChannel0` for GLSL 450. The uniforms are push constants
/// (one block per pass; Metal gets them as buffer 0); the source is a render
/// target sampled linearly. Members are not named like the Shadertoy macros,
/// which would otherwise expand inside their own definitions.
const GLSL_PRELUDE: &str = "#version 450
layout(push_constant) uniform LittyGlobals {
    vec4 resolution;
    vec4 mouse;
    vec4 date;
    float time;
    float time_delta;
    int frame;
    uint to_screen;
} _litty_g;
layout(set = 0, binding = 1) uniform texture2D _litty_tex;
layout(set = 0, binding = 2) uniform sampler _litty_smp;
layout(location = 0) out vec4 _litty_color;
#define iResolution (_litty_g.resolution.xyz)
#define iMouse (_litty_g.mouse)
#define iDate (_litty_g.date)
#define iTime (_litty_g.time)
#define iTimeDelta (_litty_g.time_delta)
#define iFrame (_litty_g.frame)
#define iChannel0 sampler2D(_litty_tex, _litty_smp)
";

/// Names that Shadertoy code uses freely and GLSL 450 keeps for itself.
const RENAMED: [&str; 3] = ["sample", "buffer", "shared"];

/// `#define`s that move [`RENAMED`] out of the way. A name the shader defines
/// itself is left to it: naga refuses a second definition.
fn renames(user: &str) -> String {
    let code = without_comments(user);
    let defined: Vec<&str> = code
        .lines()
        .filter_map(|line| {
            let name = line.trim_start().strip_prefix('#')?.trim_start().strip_prefix("define")?.trim_start();
            name.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next()
        })
        .collect();
    RENAMED.iter().filter(|name| !defined.contains(name)).map(|name| format!("#define {name} {name}_litty\n")).collect()
}

/// Wrap a user Shadertoy GLSL snippet into a GLSL 450 fragment shader. The
/// user's code is kept as written (Shadertoy's `mainImage` is valid GLSL);
/// `main` flips `fragCoord` to bottom-left for the last pass (`gl_FragCoord`
/// starts top-left on Vulkan and Metal).
pub(crate) fn wrap(user: &str) -> String {
    let renames = renames(user);
    format!(
        "{GLSL_PRELUDE}{renames}{USER_START}
{user}
{USER_END}
void main() {{
    vec2 fc = gl_FragCoord.xy;
    if (_litty_g.to_screen != 0u) {{
        fc.y = _litty_g.resolution.y - fc.y;
    }}
    vec4 color = vec4(0.0);
    mainImage(color, fc);
    _litty_color = color;
}}
"
    )
}

/// Wrap a user shader and translate it for the backend when the config loads,
/// so that a broken file is reported with its path before any window builds it.
fn validate(user: &str, translate: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    let code = without_comments(user);
    // The compiler would only say that the wrapper calls an unknown function.
    if !code.contains("mainImage") {
        return Err("missing `mainImage` entry point".to_string());
    }
    // A missing `}` makes the compiler fail in the wrapper after the user's
    // code; say where the mistake probably is.
    translate(&wrap(user)).map_err(|e| match balance(&code) {
        Ok(()) => e,
        Err(hint) => format!("{e} ({hint} in your shader?)"),
    })
}

/// `user` with each comment replaced by a space and the line ends in it, for
/// the checks below; the compiler gets the shader as written.
fn without_comments(user: &str) -> String {
    let mut code = String::with_capacity(user.len());
    let mut rest = user;
    let comment_start = |text: &str| text.match_indices('/').map(|(at, _)| at).find(|&at| text[at + 1..].starts_with(['/', '*']));
    while let Some(start) = comment_start(rest) {
        let (before, comment) = rest.split_at(start);
        let len = match comment.strip_prefix("/*") {
            Some(text) => text.find("*/").map_or(comment.len(), |end| end + "/**/".len()),
            None => line_comment_len(comment),
        };
        code.push_str(before);
        code.push(' ');
        code.extend(comment[..len].matches('\n'));
        rest = &comment[len..];
    }
    code + rest
}

/// Length of the `//` comment `text` starts with, its line end left out. A `\`
/// at the end of a line joins the next one to it.
fn line_comment_len(text: &str) -> usize {
    text.match_indices('\n')
        .map(|(end, _)| end)
        .find(|&end| {
            let line = &text[..end];
            !line.strip_suffix('\r').unwrap_or(line).ends_with('\\')
        })
        .unwrap_or(text.len())
}

/// Whether braces and parentheses pair up in code [`without_comments`].
fn balance(user: &str) -> Result<(), String> {
    let mut braces = 0i32;
    let mut parens = 0i32;
    for ch in user.chars() {
        match ch {
            '{' => braces += 1,
            '}' => {
                braces -= 1;
                if braces < 0 {
                    return Err("unmatched `}`".to_string());
                }
            }
            '(' => parens += 1,
            ')' => {
                parens -= 1;
                if parens < 0 {
                    return Err("unmatched `)`".to_string());
                }
            }
            _ => {}
        }
    }
    if braces != 0 || parens != 0 {
        return Err("unbalanced braces or parentheses".to_string());
    }
    Ok(())
}

/// Whether the shader changes over time.
fn uses_time(user: &str) -> bool {
    ["iTime", "iFrame", "iTimeDelta", "iDate"].iter().any(|n| user.contains(n))
}

/// A `custom-shader` file, translated for the backend.
pub struct Source {
    path: PathBuf,
    code: Vec<u8>,
}

/// What [`load`] made of the `custom-shader` files.
pub struct Loaded {
    pub sources: Vec<Source>,
    /// Whether any of them animates.
    pub animated: bool,
    /// A shader was left out for a reason that a config reload tries again.
    pub retry: bool,
}

/// Read, wrap and translate every `custom-shader` file; broken ones are left
/// out and added to `problems` (see [`report`]). Blocks for up to
/// [`translator::PER_LOAD`], not at all for shaders already translated.
pub fn load(paths: &[PathBuf], problems: &mut Vec<String>) -> Loaded {
    let deadline = Instant::now() + translator::PER_LOAD;
    let translate = |glsl: &str| {
        // The test harness is not Litty: it cannot be run as the translator.
        if cfg!(test) {
            crate::render::backend::translate_postfx(glsl).map_err(Failure::Shader)
        } else {
            translator::in_child(glsl, deadline)
        }
    };
    load_with(paths, problems, &mut translator::cache(), &translate)
}

fn load_with(
    paths: &[PathBuf],
    problems: &mut Vec<String>,
    cache: &mut translator::Cache,
    translate: &dyn Fn(&str) -> Result<Vec<u8>, Failure>,
) -> Loaded {
    let mut loaded = Loaded { sources: Vec::new(), animated: false, retry: false };
    let mut used = Vec::new();
    for path in paths {
        let translated = std::fs::read_to_string(path).map_err(|e| e.to_string()).and_then(|user| {
            let code = validate(&user, &mut |glsl| {
                used.push(glsl.to_string());
                cache.translate(glsl, translate).map_err(|failure| {
                    loaded.retry |= !matches!(failure, Failure::Shader(_));
                    failure.into_message()
                })
            })?;
            Ok((user, code))
        });
        match translated {
            Ok((user, code)) => {
                loaded.animated |= uses_time(&without_comments(&user));
                loaded.sources.push(Source { path: path.clone(), code });
            }
            Err(e) => problems.push(problem(path, &e)),
        }
    }
    cache.keep_only(&used);
    loaded
}

fn problem(path: &Path, error: &str) -> String {
    format!("litty: custom-shader {}: {error}", path.display())
}

/// Print `problems` on stderr unless they are the ones printed last: every
/// window loads the shaders, and again on each config reload.
pub fn report(problems: &[String]) {
    static LAST: Mutex<Option<u64>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if fresh(&mut last, problems) {
        for p in problems {
            eprintln!("{p}");
        }
    }
}

/// Whether `problems` differ from those `last` remembers (a hash of them),
/// remembering them. No problems forget the last ones, so a shader that
/// breaks again in the same way is reported again.
fn fresh(last: &mut Option<u64>, problems: &[String]) -> bool {
    if problems.is_empty() {
        *last = None;
        return false;
    }
    let mut hasher = std::hash::DefaultHasher::new();
    problems.hash(&mut hasher);
    let hash = Some(hasher.finish());
    let fresh = *last != hash;
    *last = hash;
    fresh
}

pub struct PostFx {
    /// Releases `pipelines` on drop (a config reload replaces them).
    device: Device,
    pipelines: Vec<ObjPtr>,
    /// Ping-pong targets; `targets[0]` receives the cell pass.
    targets: Vec<Texture>,
    format: TextureFormat,
    size: (u32, u32),
    start: Instant,
    last_frame: Instant,
    frame: i32,
}

impl PostFx {
    /// Build the passes for already validated `sources` (see [`load`]);
    /// shaders the backend still rejects go to `problems`. `None` when no
    /// pass is left.
    pub fn new(device: &Device, format: TextureFormat, sources: &[Source], problems: &mut Vec<String>) -> Option<Self> {
        if sources.is_empty() {
            return None;
        }
        let mut pipelines = Vec::with_capacity(sources.len());
        for source in sources {
            match device.create_postfx_pipeline(&source.code, format) {
                Ok(p) => pipelines.push(p),
                Err(e) => problems.push(problem(&source.path, &e)),
            }
        }
        if pipelines.is_empty() {
            return None;
        }
        let now = Instant::now();
        Some(PostFx {
            device: device.clone(),
            pipelines,
            targets: Vec::new(),
            format,
            size: (0, 0),
            start: now,
            last_frame: now,
            frame: 0,
        })
    }

    /// Discard offscreen ping-pong render targets to release VRAM when window shrinks.
    pub fn shrink(&mut self) {
        self.targets.clear();
        self.size = (0, 0);
    }

    /// The texture the cell pass draws into, (re)created at the window size.
    pub fn cell_target(&mut self, device: &Device, width: u32, height: u32) -> &Texture {
        let wanted = self.pipelines.len().min(2);
        if self.size != (width, height) || self.targets.len() != wanted {
            self.size = (width, height);
            self.targets = (0..wanted)
                .map(|_| Texture::new(device, width.max(1), height.max(1), self.format, true))
                .collect();
        }
        &self.targets[0]
    }

    /// Run every pass after the cell pass, ending on `screen_target`.
    pub fn run(
        &mut self,
        device: &Device,
        _queue: &Queue,
        encoder: &mut CommandEncoder,
        screen_target: crate::render::backend::SurfaceFrame,
        mouse: (f32, f32),
    ) -> crate::render::backend::SurfaceFrame {
        let now = Instant::now();
        let (w, h) = self.size;
        let date = date_now();
        let mut globals = Globals {
            resolution: [w as f32, h as f32, 1.0, 0.0],
            mouse: [mouse.0, h as f32 - mouse.1, 0.0, 0.0],
            date,
            time: (now - self.start).as_secs_f32(),
            time_delta: (now - self.last_frame).as_secs_f32(),
            frame: self.frame,
            to_screen: 0,
        };
        self.last_frame = now;
        self.frame = self.frame.wrapping_add(1);

        let sampler = device.linear_sampler();
        let last = self.pipelines.len() - 1;
        for (i, pipeline) in self.pipelines.iter().enumerate() {
            globals.to_screen = (i == last) as u32;
            let dest_ptr = if i == last {
                screen_target.texture_ptr()
            } else {
                self.targets[(i + 1) % 2].raw_ptr()
            };
            let source = &self.targets[i % 2];
            let mut pass = encoder.begin_render_pass(dest_ptr, Some([0.0, 0.0, 0.0, 1.0]));
            pass.draw_postfx(pipeline, &globals, source, sampler);
        }
        screen_target
    }
}

impl Drop for PostFx {
    fn drop(&mut self) {
        for pipeline in &self.pipelines {
            self.device.destroy_postfx_pipeline(pipeline);
        }
    }
}

/// Shadertoy's `iDate`: year, month (0-based), day, seconds since midnight (UTC).
fn date_now() -> [f32; 4] {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    [year as f32, (month - 1) as f32, day as f32, (secs % 86_400) as f32]
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }";

    /// The translation without a process of its own (`render::translator`
    /// tests that).
    fn compile(user: &str) -> Result<Vec<u8>, String> {
        validate(user, &mut |glsl| crate::render::backend::translate_postfx(glsl))
    }

    /// What the text replacement that preceded naga on macOS could not take,
    /// one case each.
    const GLSL_FEATURES: [(&str, &str); 20] = [
        ("helper using iTime", "float pulse() { return sin(iTime); }\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(pulse()); }"),
        ("helper using iResolution", "vec2 norm(vec2 p) { return p / iResolution.xy; }\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(norm(f), 0.0, 1.0); }"),
        ("helper using iChannel0", "vec4 tap(vec2 uv) { return texture(iChannel0, uv); }\nvoid mainImage(out vec4 o, in vec2 f) { o = tap(f / iResolution.xy); }"),
        ("mod", "void mainImage(out vec4 o, in vec2 f) { o = vec4(mod(f.y, 4.0), mod(f, 8.0), 1.0); }"),
        ("atan of two", "void mainImage(out vec4 o, in vec2 f) { o = vec4(atan(f.y, f.x)); }"),
        ("global const", "const float K = 0.5;\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(K); }"),
        ("global variable", "float gain = 0.5;\nvoid mainImage(out vec4 o, in vec2 f) { gain += 0.25; o = vec4(gain); }"),
        ("const array", "const float K[2] = float[2](0.25, 0.75);\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(K[0] + K[1]); }"),
        ("out of another type", "void one(out float a) { a = 1.0; }\nvoid mainImage(out vec4 o, in vec2 f) { float a; one(a); o = vec4(a); }"),
        ("inout of another type", "void wrapuv(inout vec2 p) { p = fract(p); }\nvoid mainImage(out vec4 o, in vec2 f) { vec2 p = f; wrapuv(p); o = vec4(p, 0.0, 1.0); }"),
        ("in of another type", "float lum(in vec3 c) { return c.g; }\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(lum(vec3(f, 0.0))); }"),
        ("several declarators", "void mainImage(out vec4 o, in vec2 f) { float a = 1.0, b = 0.5; o = vec4(a, b, a * b, 1.0); }"),
        ("texelFetch and textureSize", "void mainImage(out vec4 o, in vec2 f) { o = texelFetch(iChannel0, ivec2(f) % textureSize(iChannel0, 0), 0); }"),
        ("struct constructor", "struct Ray { vec2 o; vec2 d; };\nvoid mainImage(out vec4 o, in vec2 f) { Ray r = Ray(f, vec2(1.0)); o = vec4(r.o, r.d); }"),
        ("precision", "precision mediump float;\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }"),
        ("switch and derivatives", "void mainImage(out vec4 o, in vec2 f) { float d = dFdx(f.x) + fwidth(f.y); switch (int(f.x)) { case 0: o = vec4(d); break; default: o = vec4(1.0); } }"),
        ("disabled code", "#if 0\ngarbage\n#endif\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }"),
        ("names GLSL 450 reserves", "float shared(float buffer) { float sample = buffer; return sample; }\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(shared(1.0)); }"),
        ("own macro of such a name", "#define sample(p) texture(iChannel0, p)\nvoid mainImage(out vec4 o, in vec2 f) { float buffer = 0.5; o = sample(f) * buffer; }"),
        ("define", "#define PI 3.14159\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(sin(PI)); }"),
    ];

    #[test]
    fn glsl_features_translate() {
        let failures: Vec<String> =
            GLSL_FEATURES.iter().filter_map(|(name, user)| compile(user).err().map(|e| format!("{name}: {e}"))).collect();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Each mistake is reported at its line in the user's file, those that
    /// only naga's validator sees included.
    #[test]
    fn errors_name_the_line_in_the_users_file() {
        const HEAD: &str = "void mainImage(out vec4 o, in vec2 f) {\n";
        for (user, line, word) in [
            (format!("{HEAD} o = vec4(1.0);\n o = nope;\n}}"), 3, "nope"),
            (format!("{HEAD} float x = 1.0;\n x = vec3(1.0);\n o = vec4(x);\n}}"), 3, "type"),
            (format!("{HEAD} float x = 1.0\n o = vec4(x);\n}}"), 3, "Semicolon"),
            (format!("{HEAD} o = vec4(1.0);\n o = blur(o);\n}}"), 3, "blur"),
            (format!("{HEAD} vec3 c = vec3(1.0);\n c.a = 1.0;\n o = vec4(c, 1.0);\n}}"), 3, "swizzle"),
            (format!("float h() {{\n return vec2(1.0);\n}}\n{HEAD} o = vec4(h());\n}}"), 2, "return"),
        ] {
            let err = compile(&user).unwrap_err();
            assert!(err.starts_with(&format!("line {line}: ")) && err.contains(word), "{user:?}: {err}");
            assert!(!err.contains('['), "a handle of naga's: {err}");
        }
    }

    /// The renamed words take no line of the user's, and a comment's
    /// `#define` defines nothing.
    #[test]
    fn renaming_reserved_names_keeps_the_line_numbers() {
        let user = "// #define sample 1\nvoid mainImage(out vec4 o, in vec2 f) {\n float sample = 1.0;\n o = nope;\n}";
        let err = compile(user).unwrap_err();
        assert!(err.starts_with("line 4: ") && err.contains("nope"), "{err}");
        assert!(wrap(user).contains("#define sample sample_litty"));
        assert!(!wrap("#  define sample(p) p").contains("sample_litty"));
    }

    #[test]
    fn a_shader_without_main_image_says_so() {
        let err = compile("void notMain(out vec4 o, in vec2 f) { o = vec4(1.0); }").unwrap_err();
        assert!(err.contains("missing `mainImage`"), "{err}");
    }

    /// What naga writes must also get through the Metal compiler that builds
    /// the pipeline when a window opens.
    /// Needs a Metal device: without one `shared_device_and_queue` panics.
    #[cfg(target_os = "macos")]
    #[test]
    fn wrapped_shaders_compile_with_metal() {
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, _queue) = crate::render::backend::shared_device_and_queue();
        let failures: Vec<String> = [
            ("smallest", "void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }"),
            ("invert", include_str!("../../examples/shaders/invert.glsl")),
            ("scanlines", include_str!("../../examples/shaders/scanlines.glsl")),
            (
                "comments and conditionals",
                "/* a */ // */ /*\n#if 1\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }\n#endif",
            ),
            (
                "inout helper",
                "void dim(inout vec4 c) { c *= 0.5; }\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); dim(o); }",
            ),
            // A `\` on the last line splices the next one into it.
            ("brackets in comments", "// 1) a }\n/* 2) */ void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); // )\n}"),
            ("trailing backslash", "void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }\n// \\"),
            ("trailing backslash and newline", "void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0); }\n// \\\n"),
        ]
        .into_iter()
        .chain(GLSL_FEATURES)
        .filter_map(|(name, user)| {
            // `validate` as `load` does, then what `PostFx::new` does.
            let result = compile(user).and_then(|code| device.create_postfx_pipeline(&code, TextureFormat::Bgra8Unorm));
            result.err().map(|e| format!("{name}: {e}"))
        })
        .collect();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// `scanlines.glsl` at chosen times, against its own formula. A real
    /// frame takes `iTime` from the clock, so this draws the pass `run` draws
    /// with `Globals` of its own.
    #[cfg(target_os = "macos")]
    #[test]
    fn scanlines_follow_the_time() {
        const W: usize = 16;
        const H: usize = 24;
        let _gpu = crate::render::backend::TEST_GPU.lock();
        let (device, queue) = crate::render::backend::shared_device_and_queue();
        let format = TextureFormat::Rgba8Unorm;
        let src = compile(include_str!("../../examples/shaders/scanlines.glsl")).unwrap();
        let pipeline = device.create_postfx_pipeline(&src, format).unwrap();
        // A shader input is stored bottom row first; every row differs.
        let input: Vec<u8> = (0..H)
            .flat_map(|row| (0..W).flat_map(move |x| [200, (row * 8) as u8, (x * 8) as u8, 255]))
            .collect();
        let source = Texture::new(&device, W as u32, H as u32, format, false);
        source.write_rect(&queue, 0, 0, W as u32, H as u32, &input, W as u32 * 4);

        let render = |time: f32| {
            let target = Texture::new(&device, W as u32, H as u32, format, true);
            let globals = Globals { resolution: [W as f32, H as f32, 1.0, 0.0], time, to_screen: 1, ..Default::default() };
            let mut encoder = CommandEncoder::new(&queue);
            {
                let mut pass = encoder.begin_render_pass(target.raw_ptr(), Some([0.0, 0.0, 0.0, 1.0]));
                pass.draw_postfx(&pipeline, &globals, &source, device.linear_sampler());
            }
            encoder.submit_and_wait();
            let mut pixels = vec![0u8; W * H * 4];
            target.read_pixels(&mut pixels, W as u32 * 4);
            // On screen, top row first: the input's last row is the top one.
            for (row, line) in pixels.as_chunks::<{ W * 4 }>().0.iter().enumerate() {
                let frag_y = H as f32 - (row as f32 + 0.5);
                let shade = 0.85 + 0.15 * (frag_y * 1.5 + time * 4.0).sin();
                let stored = &input[(H - 1 - row) * W * 4..(H - row) * W * 4];
                for (i, (&got, &plain)) in line.iter().zip(stored).enumerate() {
                    let want = if i % 4 == 3 { f32::from(plain) } else { f32::from(plain) * shade };
                    assert!((f32::from(got) - want).abs() <= 2.0, "time {time}, row {row}, byte {i}: {got} is not {want}");
                }
            }
            pixels
        };

        assert_eq!(render(1.0), render(1.0), "the same time gives the same frame");
        assert_ne!(render(1.0), render(1.5), "another time moves the lines");
    }

    /// Nothing written in a comment counts: no bracket, name, `#define` or
    /// entry point, and no `iTime`, which would draw frame after frame.
    #[test]
    fn comments_are_not_read_as_code() {
        for comment in [
            "// 1) see below, } too, iTime\n",
            "// (\n",
            "/* 1) one\n * 2) two }\n iTime */",
            "/* // */",
            "// /*\n",
            "/**/",
            "/* ) **/",
            "// caf\u{e9} \u{1f514})\n",
            // A `\` at the end of the line carries the comment on.
            "// one \\\n ) two iTime\n",
            "// one \\\r\n ) two iTime\r\n",
        ] {
            for user in [format!("{comment}{MAIN}"), MAIN.replace(" { ", &format!(" {{ {comment}")), format!("{MAIN} {comment}")] {
                let code = without_comments(&user);
                assert_eq!(balance(&code), Ok(()), "{user:?}");
                assert!(!uses_time(&code), "{user:?}");
                assert_eq!(compile(&user).err(), None, "{user:?}");
            }
        }
        // Code right after a comment counts.
        for user in [format!("/* a */ ) {MAIN}"), format!("// a\n) {MAIN}"), format!("{MAIN} / 1)")] {
            assert!(compile(&user).is_err_and(|e| e.contains("unmatched `)`")), "{user:?}");
        }
        assert!(uses_time(&without_comments("a/* b */iTime")));
        assert!(compile(&format!("/* {MAIN} */")).is_err_and(|e| e.contains("missing `mainImage`")));
        let undeclared = "/*\n#define K 1.0\n*/ void mainImage(out vec4 o, in vec2 f) { o = vec4(K); }";
        assert!(compile(undeclared).is_err_and(|e| e.contains('K')));
        assert_eq!(without_comments("a/* x\n y */b // c\nd /* e"), "a \nb  \nd  ", "lines and words stay apart");
    }

    /// Only `iChannel0` is bound.
    #[test]
    fn channels_litty_does_not_bind_are_undeclared() {
        let err = compile("void mainImage(out vec4 o, in vec2 f) { o = texture(iChannel1, f); }").unwrap_err();
        assert!(err.contains("iChannel1"), "{err}");
    }

    /// Each problem names its file, and the good files still load.
    #[test]
    fn problems_name_the_file() {
        let dir = std::env::temp_dir().join(format!("litty-postfx-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (good, bad, missing) = (dir.join("good.glsl"), dir.join("bad.glsl"), dir.join("missing.glsl"));
        std::fs::write(&good, "#define K 0.5\nvoid mainImage(out vec4 o, in vec2 f) { o = vec4(K); }").unwrap();
        std::fs::write(&bad, "void mainImage(out vec4 o, in vec2 f) {\n o = nope;\n}").unwrap();
        let mut problems = Vec::new();
        let Loaded { sources, animated, retry } = load(&[good.clone(), bad.clone(), missing.clone()], &mut problems);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(sources.iter().map(|s| &s.path).collect::<Vec<_>>(), [&good]);
        assert!(!animated && !retry);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains(&*bad.to_string_lossy()) && problems[0].contains("nope"), "{problems:?}");
        assert!(problems[1].contains(&*missing.to_string_lossy()), "{problems:?}");
    }

    /// Whatever stops the translator, the file is named and left out, and
    /// the others still load; a next window asks for none of them again.
    #[test]
    fn a_translator_failure_skips_only_that_shader() {
        let dir = std::env::temp_dir().join(format!("litty-translate-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (hangs, good) = (dir.join("hangs.glsl"), dir.join("good.glsl"));
        std::fs::write(&hangs, format!("// HANG\n{MAIN}")).unwrap();
        std::fs::write(&good, MAIN).unwrap();
        let paths = [hangs.clone(), good.clone()];
        let asked = std::cell::Cell::new(0);
        let mut cache = translator::Cache::new();
        let mut window = |paths: &[PathBuf]| {
            let mut problems = Vec::new();
            let loaded = load_with(paths, &mut problems, &mut cache, &|glsl| {
                asked.set(asked.get() + 1);
                if glsl.contains("HANG") { Err(Failure::Retry("ran out of time".into())) } else { Ok(vec![1]) }
            });
            (loaded, problems)
        };
        for _ in 0..2 {
            let (loaded, problems) = window(&paths);
            assert_eq!(loaded.sources.iter().map(|s| &s.path).collect::<Vec<_>>(), [&good]);
            assert!(loaded.retry);
            assert_eq!(problems, [format!("litty: custom-shader {}: ran out of time", hangs.display())]);
        }
        assert_eq!(asked.get(), 2);
        // Only the current config's shaders are kept.
        assert!(!window(&paths[1..]).0.retry);
        window(&paths);
        assert_eq!(asked.get(), 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The compiler sees a missing `}` only in the wrapper after the user's
    /// code; the message says the user's shader is the likely place.
    #[test]
    fn a_missing_brace_points_at_the_users_shader() {
        let err = compile("void mainImage(out vec4 o, in vec2 f) {\n o = vec4(1.0);\n").unwrap_err();
        assert!(err.contains("unbalanced braces or parentheses in your shader?"), "{err}");
    }

    #[test]
    fn unbalanced_parentheses_point_at_the_users_shader() {
        for (user, hint) in [
            ("void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0; }", "unbalanced braces or parentheses"),
            ("void mainImage(out vec4 o, in vec2 f) { o = vec4(1.0)); }", "unmatched `)`"),
        ] {
            let err = compile(user).unwrap_err();
            assert!(err.contains(&format!("{hint} in your shader?")), "{err}");
        }
    }

    /// Every window loads the shaders (and again on each config reload);
    /// the same problems are printed once, and again after they were fixed.
    #[test]
    fn the_same_problems_are_reported_once() {
        let mut last = None;
        let (a, b) = (vec!["a".to_string()], vec!["b".to_string()]);
        assert!(fresh(&mut last, &a));
        assert!(!fresh(&mut last, &a));
        assert!(fresh(&mut last, &b));
        assert!(!fresh(&mut last, &[]));
        assert!(fresh(&mut last, &b));
    }

    #[test]
    fn date_is_plausible() {
        let [year, month, day, secs] = date_now();
        assert!(year >= 2024.0 && (0.0..12.0).contains(&month) && (1.0..=31.0).contains(&day));
        assert!((0.0..86_400.0).contains(&secs));
    }
}
