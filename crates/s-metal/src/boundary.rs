use crate::{GpuVelocityField, MetalBuffer, MetalContext};
use metal::MTLSize;
use s_field::{Grid4D, VelocityField};

/// GPU-applied velocity boundary. The simulator constructor captures the four
/// lateral faces (west, east, south, north) from the supplied ocean dataset
/// instead of inventing a flow, so the Kuroshio inflow through the south/west
/// faces is preserved rather than only the eastern outflow face.
pub struct BoundaryOperator {
    pipeline: metal::ComputePipelineState,
    prescribed: Option<(MetalBuffer, MetalBuffer, MetalBuffer, [u32; 3])>,
    dummy: (MetalBuffer, MetalBuffer, MetalBuffer),
}

impl BoundaryOperator {
    pub fn new(context: &MetalContext) -> Self {
        let library = context.load_library(include_str!("../shaders/boundary.metal"));
        let function = library.get_function("boundary_step", None).expect("boundary kernel not found");
        let pipeline = context.device().new_compute_pipeline_state_with_function(&function)
            .expect("failed to create boundary pipeline");
        let dummy = (
            MetalBuffer::from_f32(context.device(), &[0.0]),
            MetalBuffer::from_f32(context.device(), &[0.0]),
            MetalBuffer::from_f32(context.device(), &[0.0]),
        );
        Self { pipeline, prescribed: None, dummy }
    }

    /// Capture the source dataset's four lateral faces once. The captured faces
    /// remain fixed through the run; time-dependent open-boundary forcing is a
    /// later step. All four faces are preserved because the Kuroshio enters the
    /// Suruga Bay domain through the south/west faces, not the east face.
    pub fn from_velocity(context: &MetalContext, velocity: &VelocityField) -> Self {
        let mut operator = Self::new(context);
        if let Some((face_u, face_v, face_w, dims)) = velocity.prescribed_boundary_faces() {
            operator.prescribed = Some((
                MetalBuffer::from_f32(context.device(), &face_u),
                MetalBuffer::from_f32(context.device(), &face_v),
                MetalBuffer::from_f32(context.device(), &face_w),
                [dims[0] as u32, dims[1] as u32, dims[2] as u32],
            ));
        }
        operator
    }

    /// Retained for tests/examples which need the legacy synthetic inflow field.
    /// The Kuroshio enters from the south-west heading north-east and exits through
    /// the eastern face; the strongest flow is at the surface and decays with depth.
    pub fn kuroshio_inflow(&self, context: &MetalContext, velocity: &GpuVelocityField) -> GpuVelocityField {
        let grid_info = velocity.grid();
        let nx = grid_info.nx() as usize; let ny = grid_info.ny() as usize; let nz = grid_info.nz() as usize;
        let grid = Grid4D::new([1, nz, ny, nx], [1.0, grid_info.dz(), grid_info.dy(), grid_info.dx()]);
        let mut field = VelocityField::new(grid);
        let mut u = vec![0.0_f32; nx*ny*nz]; let mut v = vec![0.0_f32; nx*ny*nz];
        let w = vec![0.0_f32; nx*ny*nz];
        for z in 0..nz { let f = if nz>1 { 1.0-z as f32/(nz-1) as f32 } else { 1.0 };
            for y in 0..ny { for x in 0..nx {
                let i=z*nx*ny+y*nx+x;
                if i>=u.len(){continue;}
                if y==0 { u[i]=0.6*f; v[i]=0.5*f; }            // south inflow (north-eastward)
                else if x==0 { u[i]=0.8*f; v[i]=0.1*f; }       // west inflow (eastward)
                else if x+1==nx { u[i]=0.8*f; v[i]=0.15*f; }   // east outflow
            } }
        }
        field.u_mut().replace(u); field.v_mut().replace(v); field.w_mut().replace(w);
        GpuVelocityField::from_velocity(context, &field)
    }

    /// Apply the prescribed face entirely on the GPU (no velocity-field CPU round trip).
    pub fn apply_velocity(&self, context: &MetalContext, velocity: &mut GpuVelocityField) {
        let grid = velocity.grid();
        if grid.nx() == 0 || grid.ny() == 0 || grid.nz() == 0 { return; }
        let output = GpuVelocityField::empty(context, grid);
        let grid_buffer = MetalBuffer::from_struct(context, &grid);
        let mode_value: u32;
        let (face_u, face_v, face_w) = if let Some((u,v,w,dims)) = &self.prescribed {
            if *dims == [grid.nx(),grid.ny(),grid.nz()] { mode_value=1; (u.buffer(),v.buffer(),w.buffer()) }
            else { mode_value=0; (self.dummy.0.buffer(),self.dummy.1.buffer(),self.dummy.2.buffer()) }
        } else { mode_value=0; (self.dummy.0.buffer(),self.dummy.1.buffer(),self.dummy.2.buffer()) };
        let mode_buffer = MetalBuffer::from_struct(context, &mode_value);
        let command_buffer = context.command_queue().new_command_buffer();
        let encoder = command_buffer.new_compute_command_encoder();
        encoder.set_compute_pipeline_state(&self.pipeline);
        encoder.set_buffer(0, Some(velocity.u.buffer()), 0); encoder.set_buffer(1, Some(velocity.v.buffer()), 0);
        encoder.set_buffer(2, Some(velocity.w.buffer()), 0); encoder.set_buffer(3, Some(output.u.buffer()), 0);
        encoder.set_buffer(4, Some(output.v.buffer()), 0); encoder.set_buffer(5, Some(output.w.buffer()), 0);
        encoder.set_buffer(6, Some(grid_buffer.buffer()), 0); encoder.set_buffer(7, Some(face_u), 0);
        encoder.set_buffer(8, Some(face_v), 0); encoder.set_buffer(9, Some(face_w), 0);
        encoder.set_buffer(10, Some(mode_buffer.buffer()), 0);
        let threads=MTLSize{width:8,height:8,depth:8};
        let groups=MTLSize{width:((grid.nx()+7)/8) as u64,height:((grid.ny()+7)/8) as u64,depth:((grid.nz()+7)/8) as u64};
        encoder.dispatch_thread_groups(groups,threads); encoder.end_encoding(); context.submit(&command_buffer);
        *velocity=output;
    }
}
