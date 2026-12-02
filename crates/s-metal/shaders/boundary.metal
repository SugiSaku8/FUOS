#include <metal_stdlib>
using namespace metal;
struct GridInfo { uint nx; uint ny; uint nz; float dx; float dy; float dz; };
inline uint index3d(uint x,uint y,uint z,constant GridInfo& g){return z*g.nx*g.ny+y*g.nx+x;}

// Prescribe the lateral open boundaries.
//
// mode=1: source-data faces captured from the initial field. Each face buffer is
//   laid out as [west(ny*nz), east(ny*nz), south(nx*nz), north(nx*nz)]:
//     west/east indexed z*ny+y, south/north indexed z*nx+x.
//   The Kuroshio enters through the south/west faces and exits through the east
//   face, so all four faces are restored every step to keep the bay-mouth
//   exchange consistent with the volume budget.
// mode=0: legacy synthetic Kuroshio for standalone solver examples without source
//   data. The current enters from the south-west heading north-east (inflow) and
//   continues out through the eastern face; it is NOT an eastward jet imposed on
//   the eastern boundary (which would be outflow, not inflow).
kernel void boundary_step(
    device const float* in_u [[buffer(0)]], device const float* in_v [[buffer(1)]], device const float* in_w [[buffer(2)]],
    device float* out_u [[buffer(3)]], device float* out_v [[buffer(4)]], device float* out_w [[buffer(5)]],
    constant GridInfo& grid [[buffer(6)]],
    device const float* face_u [[buffer(7)]], device const float* face_v [[buffer(8)]], device const float* face_w [[buffer(9)]],
    constant uint& mode [[buffer(10)]], uint3 gid [[thread_position_in_grid]]) {
    const uint x=gid.x,y=gid.y,z=gid.z;
    if(x>=grid.nx||y>=grid.ny||z>=grid.nz)return;
    const uint i=index3d(x,y,z,grid);
    out_u[i]=in_u[i]; out_v[i]=in_v[i]; out_w[i]=in_w[i];

    if(mode==1){
        const uint yz=grid.ny*grid.nz;
        const uint xz=grid.nx*grid.nz;
        const uint fy=z*grid.ny+y;
        const uint fx=z*grid.nx+x;
        if(x==0){out_u[i]=face_u[fy];out_v[i]=face_v[fy];out_w[i]=face_w[fy];}
        if(x==grid.nx-1){const uint f=yz+fy;out_u[i]=face_u[f];out_v[i]=face_v[f];out_w[i]=face_w[f];}
        if(y==0){const uint f=2*yz+fx;out_u[i]=face_u[f];out_v[i]=face_v[f];out_w[i]=face_w[f];}
        if(y==grid.ny-1){const uint f=2*yz+xz+fx;out_u[i]=face_u[f];out_v[i]=face_v[f];out_w[i]=face_w[f];}
    } else {
        const float depth_factor=grid.nz>1 ? 1.0f-float(z)/float(grid.nz-1) : 1.0f;
        // South face: Kuroshio branch flowing north-east into the domain/bay.
        if(y==0){out_u[i]=0.6f*depth_factor;out_v[i]=0.5f*depth_factor;out_w[i]=0.0f;}
        // West face: eastward inflow feeding the along-coast current.
        if(x==0){out_u[i]=0.8f*depth_factor;out_v[i]=0.1f*depth_factor;out_w[i]=0.0f;}
        // East face: continued eastward outflow.
        if(x==grid.nx-1){out_u[i]=0.8f*depth_factor;out_v[i]=0.15f*depth_factor;out_w[i]=0.0f;}
    }
}
