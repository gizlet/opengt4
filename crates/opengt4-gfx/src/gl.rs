//! Minimal OpenGL 3.3 Core / OpenGL ES 3.0 function table loaded via `SDL_GL_GetProcAddress`.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_uint, c_void};

use crate::sdl::SdlWindow;

pub type GLenum = c_uint;
pub type GLboolean = u8;
pub type GLbitfield = c_uint;
pub type GLint = c_int;
pub type GLuint = c_uint;
pub type GLsizei = c_int;
pub type GLfloat = f32;
pub type GLsizeiptr = isize;

pub const GL_FALSE: GLboolean = 0;
pub const GL_TRUE: GLboolean = 1;
pub const GL_DEPTH_BUFFER_BIT: GLbitfield = 0x0000_0100;
pub const GL_COLOR_BUFFER_BIT: GLbitfield = 0x0000_4000;
pub const GL_TRIANGLES: GLenum = 0x0004;
pub const GL_LEQUAL: GLenum = 0x0203;
pub const GL_SRC_ALPHA: GLenum = 0x0302;
pub const GL_ONE_MINUS_SRC_ALPHA: GLenum = 0x0303;
pub const GL_BACK: GLenum = 0x0405;
pub const GL_CULL_FACE: GLenum = 0x0B44;
pub const GL_DEPTH_TEST: GLenum = 0x0B71;
pub const GL_BLEND: GLenum = 0x0BE2;
pub const GL_UNPACK_ALIGNMENT: GLenum = 0x0CF5;
pub const GL_PACK_ALIGNMENT: GLenum = 0x0D05;
pub const GL_TEXTURE_2D: GLenum = 0x0DE1;
pub const GL_UNSIGNED_BYTE: GLenum = 0x1401;
pub const GL_UNSIGNED_INT: GLenum = 0x1405;
pub const GL_FLOAT: GLenum = 0x1406;
pub const GL_RGB: GLenum = 0x1907;
pub const GL_RGBA: GLenum = 0x1908;
pub const GL_RGBA8: GLenum = 0x8058;
pub const GL_LINEAR: GLint = 0x2601;
pub const GL_LINEAR_MIPMAP_LINEAR: GLint = 0x2703;
pub const GL_TEXTURE_MAG_FILTER: GLenum = 0x2800;
pub const GL_TEXTURE_MIN_FILTER: GLenum = 0x2801;
pub const GL_TEXTURE_WRAP_S: GLenum = 0x2802;
pub const GL_TEXTURE_WRAP_T: GLenum = 0x2803;
pub const GL_REPEAT: GLint = 0x2901;
pub const GL_CLAMP_TO_EDGE: GLint = 0x812F;
pub const GL_TEXTURE0: GLenum = 0x84C0;
pub const GL_ARRAY_BUFFER: GLenum = 0x8892;
pub const GL_ELEMENT_ARRAY_BUFFER: GLenum = 0x8893;
pub const GL_STATIC_DRAW: GLenum = 0x88E4;
pub const GL_DYNAMIC_DRAW: GLenum = 0x88E8;
pub const GL_ONE: GLenum = 1;
pub const GL_FRAGMENT_SHADER: GLenum = 0x8B30;
pub const GL_VERTEX_SHADER: GLenum = 0x8B31;
pub const GL_COMPILE_STATUS: GLenum = 0x8B81;
pub const GL_LINK_STATUS: GLenum = 0x8B82;
pub const GL_FRAMEBUFFER: GLenum = 0x8D40;
pub const GL_RENDERBUFFER: GLenum = 0x8D41;
pub const GL_DEPTH_COMPONENT24: GLenum = 0x81A6;
pub const GL_COLOR_ATTACHMENT0: GLenum = 0x8CE0;
pub const GL_DEPTH_ATTACHMENT: GLenum = 0x8D00;
pub const GL_FRAMEBUFFER_COMPLETE: GLenum = 0x8CD5;
pub const GL_FRONT_AND_BACK: GLenum = 0x0408;
pub const GL_LINE: GLenum = 0x1B01;
pub const GL_FILL: GLenum = 0x1B02;

#[allow(non_snake_case)]
pub struct Gl {
    pub Viewport: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei),
    pub ClearColor: unsafe extern "C" fn(GLfloat, GLfloat, GLfloat, GLfloat),
    pub Clear: unsafe extern "C" fn(GLbitfield),
    pub Enable: unsafe extern "C" fn(GLenum),
    pub Disable: unsafe extern "C" fn(GLenum),
    pub DepthMask: unsafe extern "C" fn(GLboolean),
    pub DepthFunc: unsafe extern "C" fn(GLenum),
    pub BlendFunc: unsafe extern "C" fn(GLenum, GLenum),
    pub CullFace: unsafe extern "C" fn(GLenum),
    pub PixelStorei: unsafe extern "C" fn(GLenum, GLint),
    pub ReadPixels: unsafe extern "C" fn(GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, *mut c_void),
    pub PolygonMode: Option<unsafe extern "C" fn(GLenum, GLenum)>,

    pub GenVertexArrays: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub BindVertexArray: unsafe extern "C" fn(GLuint),
    pub DeleteVertexArrays: unsafe extern "C" fn(GLsizei, *const GLuint),

    pub GenBuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub BindBuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub BufferData: unsafe extern "C" fn(GLenum, GLsizeiptr, *const c_void, GLenum),
    pub DeleteBuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub EnableVertexAttribArray: unsafe extern "C" fn(GLuint),
    pub VertexAttribPointer: unsafe extern "C" fn(GLuint, GLint, GLenum, GLboolean, GLsizei, *const c_void),

    pub DrawArrays: unsafe extern "C" fn(GLenum, GLint, GLsizei),
    pub DrawElements: unsafe extern "C" fn(GLenum, GLsizei, GLenum, *const c_void),

    pub GenTextures: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub DeleteTextures: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub ActiveTexture: unsafe extern "C" fn(GLenum),
    pub BindTexture: unsafe extern "C" fn(GLenum, GLuint),
    pub TexImage2D: unsafe extern "C" fn(GLenum, GLint, GLint, GLsizei, GLsizei, GLint, GLenum, GLenum, *const c_void),
    pub TexParameteri: unsafe extern "C" fn(GLenum, GLenum, GLint),
    pub GenerateMipmap: unsafe extern "C" fn(GLenum),

    pub CreateShader: unsafe extern "C" fn(GLenum) -> GLuint,
    pub ShaderSource: unsafe extern "C" fn(GLuint, GLsizei, *const *const c_char, *const GLint),
    pub CompileShader: unsafe extern "C" fn(GLuint),
    pub GetShaderiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    pub GetShaderInfoLog: unsafe extern "C" fn(GLuint, GLsizei, *mut GLsizei, *mut c_char),
    pub DeleteShader: unsafe extern "C" fn(GLuint),

    pub CreateProgram: unsafe extern "C" fn() -> GLuint,
    pub AttachShader: unsafe extern "C" fn(GLuint, GLuint),
    pub LinkProgram: unsafe extern "C" fn(GLuint),
    pub GetProgramiv: unsafe extern "C" fn(GLuint, GLenum, *mut GLint),
    pub GetProgramInfoLog: unsafe extern "C" fn(GLuint, GLsizei, *mut GLsizei, *mut c_char),
    pub UseProgram: unsafe extern "C" fn(GLuint),
    pub DeleteProgram: unsafe extern "C" fn(GLuint),
    pub GetUniformLocation: unsafe extern "C" fn(GLuint, *const c_char) -> GLint,
    pub Uniform1i: unsafe extern "C" fn(GLint, GLint),
    pub Uniform1f: unsafe extern "C" fn(GLint, GLfloat),
    pub Uniform3f: unsafe extern "C" fn(GLint, GLfloat, GLfloat, GLfloat),
    pub Uniform2f: unsafe extern "C" fn(GLint, GLfloat, GLfloat),
    pub Uniform4f: unsafe extern "C" fn(GLint, GLfloat, GLfloat, GLfloat, GLfloat),
    pub UniformMatrix4fv: unsafe extern "C" fn(GLint, GLsizei, GLboolean, *const GLfloat),

    pub GenFramebuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub BindFramebuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub DeleteFramebuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub FramebufferTexture2D: unsafe extern "C" fn(GLenum, GLenum, GLenum, GLuint, GLint),
    pub GenRenderbuffers: unsafe extern "C" fn(GLsizei, *mut GLuint),
    pub BindRenderbuffer: unsafe extern "C" fn(GLenum, GLuint),
    pub RenderbufferStorage: unsafe extern "C" fn(GLenum, GLenum, GLsizei, GLsizei),
    pub FramebufferRenderbuffer: unsafe extern "C" fn(GLenum, GLenum, GLenum, GLuint),
    pub DeleteRenderbuffers: unsafe extern "C" fn(GLsizei, *const GLuint),
    pub CheckFramebufferStatus: unsafe extern "C" fn(GLenum) -> GLenum,
}

unsafe fn load_fn<T>(win: &SdlWindow, name: &str) -> Result<T, String> {
    let ptr = win.proc_address(name);
    if ptr.is_null() {
        return Err(format!("missing GL symbol: {name}"));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

impl Gl {
    pub fn load(win: &SdlWindow) -> Result<Self, String> {
        unsafe {
            let pm = if win.is_gles {
                None
            } else {
                let p = win.proc_address("glPolygonMode");
                if p.is_null() {
                    None
                } else {
                    Some(std::mem::transmute_copy(&p))
                }
            };
            Ok(Self {
                Viewport: load_fn(win, "glViewport")?,
                ClearColor: load_fn(win, "glClearColor")?,
                Clear: load_fn(win, "glClear")?,
                Enable: load_fn(win, "glEnable")?,
                Disable: load_fn(win, "glDisable")?,
                DepthMask: load_fn(win, "glDepthMask")?,
                DepthFunc: load_fn(win, "glDepthFunc")?,
                BlendFunc: load_fn(win, "glBlendFunc")?,
                CullFace: load_fn(win, "glCullFace")?,
                PixelStorei: load_fn(win, "glPixelStorei")?,
                ReadPixels: load_fn(win, "glReadPixels")?,
                PolygonMode: pm,
                GenVertexArrays: load_fn(win, "glGenVertexArrays")?,
                BindVertexArray: load_fn(win, "glBindVertexArray")?,
                DeleteVertexArrays: load_fn(win, "glDeleteVertexArrays")?,
                GenBuffers: load_fn(win, "glGenBuffers")?,
                BindBuffer: load_fn(win, "glBindBuffer")?,
                BufferData: load_fn(win, "glBufferData")?,
                DeleteBuffers: load_fn(win, "glDeleteBuffers")?,
                EnableVertexAttribArray: load_fn(win, "glEnableVertexAttribArray")?,
                VertexAttribPointer: load_fn(win, "glVertexAttribPointer")?,
                DrawArrays: load_fn(win, "glDrawArrays")?,
                DrawElements: load_fn(win, "glDrawElements")?,
                GenTextures: load_fn(win, "glGenTextures")?,
                DeleteTextures: load_fn(win, "glDeleteTextures")?,
                ActiveTexture: load_fn(win, "glActiveTexture")?,
                BindTexture: load_fn(win, "glBindTexture")?,
                TexImage2D: load_fn(win, "glTexImage2D")?,
                TexParameteri: load_fn(win, "glTexParameteri")?,
                GenerateMipmap: load_fn(win, "glGenerateMipmap")?,
                CreateShader: load_fn(win, "glCreateShader")?,
                ShaderSource: load_fn(win, "glShaderSource")?,
                CompileShader: load_fn(win, "glCompileShader")?,
                GetShaderiv: load_fn(win, "glGetShaderiv")?,
                GetShaderInfoLog: load_fn(win, "glGetShaderInfoLog")?,
                DeleteShader: load_fn(win, "glDeleteShader")?,
                CreateProgram: load_fn(win, "glCreateProgram")?,
                AttachShader: load_fn(win, "glAttachShader")?,
                LinkProgram: load_fn(win, "glLinkProgram")?,
                GetProgramiv: load_fn(win, "glGetProgramiv")?,
                GetProgramInfoLog: load_fn(win, "glGetProgramInfoLog")?,
                UseProgram: load_fn(win, "glUseProgram")?,
                DeleteProgram: load_fn(win, "glDeleteProgram")?,
                GetUniformLocation: load_fn(win, "glGetUniformLocation")?,
                Uniform1i: load_fn(win, "glUniform1i")?,
                Uniform1f: load_fn(win, "glUniform1f")?,
                Uniform3f: load_fn(win, "glUniform3f")?,
                Uniform2f: load_fn(win, "glUniform2f")?,
                Uniform4f: load_fn(win, "glUniform4f")?,
                UniformMatrix4fv: load_fn(win, "glUniformMatrix4fv")?,
                GenFramebuffers: load_fn(win, "glGenFramebuffers")?,
                BindFramebuffer: load_fn(win, "glBindFramebuffer")?,
                DeleteFramebuffers: load_fn(win, "glDeleteFramebuffers")?,
                FramebufferTexture2D: load_fn(win, "glFramebufferTexture2D")?,
                GenRenderbuffers: load_fn(win, "glGenRenderbuffers")?,
                BindRenderbuffer: load_fn(win, "glBindRenderbuffer")?,
                RenderbufferStorage: load_fn(win, "glRenderbufferStorage")?,
                FramebufferRenderbuffer: load_fn(win, "glFramebufferRenderbuffer")?,
                DeleteRenderbuffers: load_fn(win, "glDeleteRenderbuffers")?,
                CheckFramebufferStatus: load_fn(win, "glCheckFramebufferStatus")?,
            })
        }
    }

    pub fn uniform_loc(&self, prog: GLuint, name: &str) -> GLint {
        let c = CString::new(name).unwrap();
        unsafe { (self.GetUniformLocation)(prog, c.as_ptr()) }
    }
}
