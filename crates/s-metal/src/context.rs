use metal::{CommandBufferRef, CommandQueue, CompileOptions, Device, Library};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct MetalContext {
    device: Device,

    queue: CommandQueue,

    /// When true, `submit` commits command buffers without waiting for GPU
    /// completion. Command buffers issued to the same queue execute in order,
    /// so a whole solver step can be encoded as many dispatches with a single
    /// CPU/GPU synchronization at the end instead of one wait per operator.
    batching: AtomicBool,
}

impl MetalContext {
    pub fn new() -> Self {
        let device = Device::system_default().expect("Metal device not found");

        let queue = device.new_command_queue();

        Self { device, queue, batching: AtomicBool::new(false) }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    pub fn command_queue(&self) -> &CommandQueue {
        &self.queue
    }
    pub fn queue(&self) -> &CommandQueue {
        &self.queue
    }

    /// Enable/disable batched submission for a multi-operator solver step.
    /// While enabled, `submit` only commits; the caller must disable batching
    /// before the final operator (or otherwise wait) so subsequent CPU readback
    /// sees completed results.
    pub fn set_batching(&self, enabled: bool) {
        self.batching.store(enabled, Ordering::Relaxed);
    }

    /// Commit a command buffer, waiting for completion only when not batching.
    /// Accepts `&CommandBufferRef` (what `new_command_buffer()` returns); owned
    /// `&CommandBuffer` values coerce via `Deref`, and `&&CommandBufferRef`
    /// call sites coerce via the blanket `&T: Deref<Target = T>` impl.
    pub fn submit(&self, command_buffer: &CommandBufferRef) {
        command_buffer.commit();
        if !self.batching.load(Ordering::Relaxed) {
            command_buffer.wait_until_completed();
        }
    }

    /// Compile Metal shader source
    pub fn load_library(&self, source: &str) -> Library {
        self.device
            .new_library_with_source(source, &CompileOptions::new())
            .expect("Failed to compile Metal shader")
    }
}
