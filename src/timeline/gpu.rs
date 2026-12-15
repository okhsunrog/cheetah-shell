//! Optional asynchronous timer queries in the renderer's own GLES context.
//! Never wait for a result or mix up the CPU clock and the GPU clock.
use crate::presentation::FrameId;
use smithay::backend::renderer::gles::ffi::{self, Gles2};
use std::{collections::VecDeque, ffi::CStr};

const DISJOINT: u32 = 0x8FBB;
const QUERY_COUNTER_BITS: u32 = 0x8864;
const MAX_PENDING: usize = 8;

#[derive(Default)]
pub struct Timer {
    supported: Option<bool>,
    pending: VecDeque<(FrameId, u32)>,
    pub lost: u64,
}

fn available(gl: &Gles2) -> bool {
    if !gl.BeginQuery.is_loaded()
        || !gl.EndQuery.is_loaded()
        || !gl.GenQueries.is_loaded()
        || !gl.DeleteQueries.is_loaded()
        || !gl.GetQueryiv.is_loaded()
        || !gl.GetQueryObjectuiv.is_loaded()
    {
        return false;
    }
    // SAFETY: called inside GlesFrame::with_context. The extension
    // string is owned by the current GL context for its lifetime.
    unsafe {
        let p = gl.GetString(ffi::EXTENSIONS);
        if p.is_null()
            || !CStr::from_ptr(p.cast())
                .to_bytes()
                .split(|b| *b == b' ')
                .any(|token| token == b"GL_EXT_disjoint_timer_query")
        {
            return false;
        }
        let mut bits = 0;
        gl.GetQueryiv(glow::TIME_ELAPSED, QUERY_COUNTER_BITS, &mut bits);
        bits >= 32
    }
}

impl Timer {
    pub fn supported(&self) -> Option<bool> {
        self.supported
    }

    pub fn begin(&mut self, gl: &Gles2) -> Option<u32> {
        if !*self.supported.get_or_insert_with(|| available(gl)) {
            return None;
        }
        if self.pending.len() >= MAX_PENDING {
            self.lost += 1;
            return None;
        }
        // SAFETY: only one query may be open on the composition context.
        // Each begin is paired with end before Smithay finishes the frame.
        unsafe {
            let mut query = 0;
            gl.GenQueries(1, &mut query);
            if query == 0 {
                self.supported = Some(false);
                return None;
            }
            gl.BeginQuery(glow::TIME_ELAPSED, query);
            Some(query)
        }
    }

    pub fn end(&mut self, gl: &Gles2, frame: FrameId, query: u32) {
        // SAFETY: this is the same context and target used for begin.
        unsafe {
            gl.EndQuery(glow::TIME_ELAPSED);
        }
        self.pending.push_back((frame, query));
    }

    pub fn poll(&mut self, gl: &Gles2, mut sample: impl FnMut(FrameId, u64)) {
        if self.pending.is_empty() {
            return;
        }
        let mut samples = [None; MAX_PENDING];
        // SAFETY: these names belong to this context. Query the value
        // only after availability and discard saturated 32-bit results.
        unsafe {
            for result in &mut samples {
                let Some(&(id, q)) = self.pending.front() else {
                    break;
                };
                let mut ready = 0;
                gl.GetQueryObjectuiv(q, ffi::QUERY_RESULT_AVAILABLE, &mut ready);
                if ready == 0 {
                    break;
                }
                let mut ns = 0;
                gl.GetQueryObjectuiv(q, ffi::QUERY_RESULT, &mut ns);
                self.pending.pop_front();
                gl.DeleteQueries(1, &q);
                if ns == u32::MAX {
                    self.lost += 1;
                } else {
                    *result = Some((id, u64::from(ns)));
                }
            }
            // Disjoint can invalidate both just-read and still pending
            // intervals. Check after reading and before publishing.
            let mut disjoint = 0;
            gl.GetIntegerv(DISJOINT, &mut disjoint);
            if disjoint != 0 {
                self.lost += (self.pending.len() + samples.iter().flatten().count()) as u64;
                for (_, q) in self.pending.drain(..) {
                    gl.DeleteQueries(1, &q);
                }
                return;
            }
        }
        for (frame, ns) in samples.into_iter().flatten() {
            sample(frame, ns);
        }
    }
}
