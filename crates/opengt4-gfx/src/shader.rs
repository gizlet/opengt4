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
uniform int uMode; // 0 = textured+lit, 1 = clay, 2 = normals
uniform int uIsCourse;
uniform vec3 uEyePos;
uniform vec3 uSunDir;
uniform vec4 uDiffuse;
uniform vec3 uSpecular;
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

    vec4 base = vec4(0.78, 0.80, 0.84, 1.0);
    if (uMode == 0) {
        base = vColor * uDiffuse;
        if (uUseTex != 0) {
            vec4 tex = texture(uTex, vUv);
            base *= tex;
            if (uIsCourse != 0 && tex.a < 0.20) {
                discard;
            }
        }
    }

    vec3 l = normalize(uSunDir);
    vec3 v = normalize(uEyePos - vWorldPos);
    vec3 h = normalize(l + v);

    float ndotl = max(dot(n, l), 0.0);
    float hemi = n.y * 0.5 + 0.5;
    vec3 skyCol = (uIsCourse != 0) ? vec3(0.58, 0.66, 0.78) : vec3(0.50, 0.54, 0.62);
    vec3 gndCol = (uIsCourse != 0) ? vec3(0.32, 0.31, 0.28) : vec3(0.20, 0.21, 0.25);
    vec3 ambient = mix(gndCol, skyCol, hemi);

    float specPow = (uIsCourse != 0) ? 16.0 : 56.0;
    float spec = pow(max(dot(n, h), 0.0), specPow);
    float fresnel = pow(1.0 - max(dot(n, v), 0.0), 3.5);

    vec3 lit = base.rgb * (ambient + vec3(1.0, 0.96, 0.90) * ndotl * 0.92);
    if (uIsCourse == 0 && uMode == 0) {
        lit += uSpecular * spec * 0.65 + vec3(0.26, 0.30, 0.38) * fresnel * 0.42;
    }

    // Gentle distance fog for large courses, scaled by scene radius.
    if (uIsCourse != 0 && uFogRange.y > uFogRange.x) {
        float dist = length(uEyePos - vWorldPos);
        float fog = clamp((dist - uFogRange.x) / (uFogRange.y - uFogRange.x), 0.0, 0.42);
        vec3 fogCol = vec3(0.70, 0.80, 0.92);
        lit = mix(lit, fogCol, fog);
    }

    FragColor = vec4(lit, clamp(base.a, 0.0, 1.0));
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
out vec4 FragColor;
void main() {
    float t = clamp(vUv.y, 0.0, 1.0);
    FragColor = vec4(mix(uBottom, uTop, pow(t, 0.75)), 1.0);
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
