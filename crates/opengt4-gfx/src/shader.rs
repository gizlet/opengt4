//! Dual OpenGL 3.3 Core / OpenGL ES 3.0 shaders.

use std::os::raw::c_char;

use crate::gl::*;

pub const MESH_VERT_BODY: &str = r#"
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec2 aUv;
layout(location = 3) in vec4 aColor;

uniform mat4 uViewProj;
uniform mat4 uModel;

out vec3 vWorldPos;
out vec3 vNormal;
out vec2 vUv;
out vec4 vColor;

void main() {
    vec4 wp = uModel * vec4(aPos, 1.0);
    vWorldPos = wp.xyz;
    vNormal = mat3(uModel) * aNormal;
    vUv = aUv;
    vColor = aColor;
    gl_Position = uViewProj * wp;
}
"#;

pub const MESH_FRAG_BODY: &str = r#"
in vec3 vWorldPos;
in vec3 vNormal;
in vec2 vUv;
in vec4 vColor;

uniform sampler2D uTex;
uniform int uUseTex;
uniform int uAlphaMode; // 0 = opaque (ignore tex.a), 1 = cutout, 2 = blend
uniform int uMode;      // 0 = textured+lit, 1 = clay, 2 = normals
uniform int uIsCourse;
uniform int uUnlit;
uniform vec3 uEyePos;
uniform vec3 uSunDir;
uniform vec4 uDiffuse;
uniform vec3 uSpecular;
uniform vec3 uEmissive;
uniform vec2 uFogRange;

out vec4 FragColor;

void main() {
    vec3 n = normalize(vNormal);
    if (!gl_FrontFacing) {
        n = -n;
    }
    if (uMode == 2) {
        FragColor = vec4(n * 0.5 + 0.5, 1.0);
        return;
    }

    vec4 base = vec4(0.80, 0.82, 0.86, 1.0);
    float outAlpha = uDiffuse.a;
    if (uMode == 0) {
        base = vec4(vColor.rgb * uDiffuse.rgb, 1.0);
        outAlpha = vColor.a * uDiffuse.a;
        if (uUseTex != 0) {
            vec4 tex = texture(uTex, vUv);
            base.rgb *= tex.rgb;
            if (uAlphaMode == 1) {
                if (tex.a < 0.25) {
                    discard;
                }
                outAlpha = 1.0;
            } else if (uAlphaMode == 2) {
                outAlpha *= tex.a;
            } else {
                outAlpha = 1.0;
            }
        } else if (uAlphaMode == 0) {
            outAlpha = 1.0;
        }
    } else {
        outAlpha = 1.0;
    }

    vec3 lit;
    if (uUnlit != 0) {
        lit = base.rgb + uEmissive;
    } else {
        vec3 l = normalize(uSunDir);
        vec3 v = normalize(uEyePos - vWorldPos);
        vec3 h = normalize(l + v);

        float ndotl = max(dot(n, l), 0.0);
        float fill = max(dot(n, normalize(vec3(-l.x, 0.35, -l.z))), 0.0);
        float hemi = n.y * 0.5 + 0.5;
        vec3 skyCol = (uIsCourse != 0) ? vec3(0.62, 0.70, 0.82) : vec3(0.56, 0.62, 0.72);
        vec3 gndCol = (uIsCourse != 0) ? vec3(0.36, 0.34, 0.31) : vec3(0.24, 0.25, 0.29);
        vec3 ambient = mix(gndCol, skyCol, hemi);

        float specPow = (uIsCourse != 0) ? 18.0 : 64.0;
        float spec = pow(max(dot(n, h), 0.0), specPow);
        float fresnel = pow(1.0 - max(dot(n, v), 0.0), 3.2);

        if (uIsCourse != 0 && uMode == 0) {
            // PS2 course meshes bake static lighting/AO into vertex colors (mean ~0.53) and dark
            // textures; avoid double-darkening and apply a gentle daylight hemisphere + lift.
            vec3 sunTint = mix(vec3(0.84, 0.89, 0.96), vec3(1.18, 1.15, 1.07), ndotl * 0.55 + hemi * 0.45);
            lit = base.rgb * sunTint * 1.62 + uEmissive;
            lit = pow(max(lit, vec3(0.0)), vec3(0.88));
        } else {
            lit = base.rgb * (ambient + vec3(1.06, 1.02, 0.95) * ndotl * 0.98 + vec3(0.42, 0.48, 0.58) * fill * 0.30);
            if (uIsCourse == 0 && uMode == 0) {
                float specLum = max(uSpecular.r, max(uSpecular.g, uSpecular.b));
                vec3 envRefl = mix(vec3(0.18, 0.20, 0.25), vec3(0.80, 0.90, 1.0), clamp(reflect(-v, n).y * 0.5 + 0.5, 0.0, 1.0));
                lit += uSpecular * spec * 0.80 + envRefl * fresnel * (0.42 * specLum);
            }
            lit += uEmissive;
        }

        // Gentle distance fog for large courses.
        if (uIsCourse != 0 && uFogRange.y > uFogRange.x) {
            float dist = length(uEyePos - vWorldPos);
            float fog = clamp((dist - uFogRange.x) / (uFogRange.y - uFogRange.x), 0.0, 0.42);
            vec3 fogCol = vec3(0.72, 0.82, 0.94);
            lit = mix(lit, fogCol, fog);
        }
    }

    // Subtle lift so shadowed PS2 textures read crisply on modern displays.
    lit = clamp(lit, 0.0, 1.0);
    FragColor = vec4(lit, clamp(outAlpha, 0.0, 1.0));
}
"#;

pub const SKY_VERT_BODY: &str = r#"
out vec2 vUv;
void main() {
    vec2 pos = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);
    vUv = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.9999, 1.0);
}
"#;

pub const SKY_FRAG_BODY: &str = r#"
in vec2 vUv;
uniform vec3 uTop;
uniform vec3 uBottom;
uniform float uHorizon;
out vec4 FragColor;
void main() {
    float span = max(1.0 - uHorizon, 0.01);
    float t = clamp((vUv.y - uHorizon) / span, 0.0, 1.0);
    FragColor = vec4(mix(uBottom, uTop, pow(t, 0.62)), 1.0);
}
"#;

pub const HUD_VERT_BODY: &str = r#"
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec4 aColor;
uniform vec2 uScreen;
out vec4 vColor;
void main() {
    vec2 ndc = (aPos / uScreen) * 2.0 - 1.0;
    gl_Position = vec4(ndc.x, -ndc.y, 0.0, 1.0);
    vColor = aColor;
}
"#;

pub const HUD_FRAG_BODY: &str = r#"
in vec4 vColor;
out vec4 FragColor;
void main() {
    FragColor = vColor;
}
"#;

pub fn compile_program(gl: &Gl, is_gles: bool, vert_body: &str, frag_body: &str) -> Result<GLuint, String> {
    let header_v = if is_gles {
        "#version 300 es\nprecision highp float;\n"
    } else {
        "#version 330 core\n"
    };
    let header_f = if is_gles {
        "#version 300 es\nprecision mediump float;\n"
    } else {
        "#version 330 core\n"
    };
    let vs = compile_stage(gl, GL_VERTEX_SHADER, &format!("{header_v}{vert_body}"))?;
    let fs = match compile_stage(gl, GL_FRAGMENT_SHADER, &format!("{header_f}{frag_body}")) {
        Ok(s) => s,
        Err(e) => {
            unsafe { (gl.DeleteShader)(vs) };
            return Err(e);
        }
    };
    unsafe {
        let prog = (gl.CreateProgram)();
        (gl.AttachShader)(prog, vs);
        (gl.AttachShader)(prog, fs);
        (gl.LinkProgram)(prog);
        (gl.DeleteShader)(vs);
        (gl.DeleteShader)(fs);
        let mut ok = 0;
        (gl.GetProgramiv)(prog, GL_LINK_STATUS, &mut ok);
        if ok == 0 {
            let mut buf = [0u8; 2048];
            let mut len = 0;
            (gl.GetProgramInfoLog)(prog, buf.len() as GLsizei, &mut len, buf.as_mut_ptr() as *mut c_char);
            (gl.DeleteProgram)(prog);
            return Err(format!(
                "shader link failed: {}",
                String::from_utf8_lossy(&buf[..len.max(0) as usize])
            ));
        }
        Ok(prog)
    }
}

fn compile_stage(gl: &Gl, stage: GLenum, src: &str) -> Result<GLuint, String> {
    unsafe {
        let sh = (gl.CreateShader)(stage);
        let ptr = src.as_ptr() as *const c_char;
        let len = src.len() as GLint;
        (gl.ShaderSource)(sh, 1, &ptr, &len);
        (gl.CompileShader)(sh);
        let mut ok = 0;
        (gl.GetShaderiv)(sh, GL_COMPILE_STATUS, &mut ok);
        if ok == 0 {
            let mut buf = [0u8; 2048];
            let mut n = 0;
            (gl.GetShaderInfoLog)(sh, buf.len() as GLsizei, &mut n, buf.as_mut_ptr() as *mut c_char);
            (gl.DeleteShader)(sh);
            return Err(format!(
                "shader compile failed: {}",
                String::from_utf8_lossy(&buf[..n.max(0) as usize])
            ));
        }
        Ok(sh)
    }
}
