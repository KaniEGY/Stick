//! Experimental bounded GPU brush arithmetic probe. Compiled only for tests.
//! The production CPU renderer remains authoritative. No UI or project
//! mutation and no GPU initialization during ordinary drawing.
use eframe::egui_wgpu::wgpu;
use wgpu::util::DeviceExt;
use std::{future::Future,sync::Arc,task::{Context,Poll,Wake,Waker},thread,time::Instant};

const MAX_JOBS:usize=262_144;
const GROUP:u32=64;
const SHADER:&str=r#"
struct Job {
    from_pixel: u32,
    to_pixel: u32,
    weight: u32,
}
@group(0) @binding(0) var<storage,read> jobs: array<Job>;
@group(0) @binding(1) var<storage,read_write> result: array<u32>;

fn blend_channel(a:u32,b:u32,w:u32)->u32 {
    return (a*(255u-w)+b*w+127u)/255u;
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id:vec3<u32>) {
    let i=id.x;
    if i>=arrayLength(&jobs) { return; }
    let job=jobs[i];
    let w=min(job.weight,255u);
    var value=0u;
    for(var k=0u;k<4u;k=k+1u) {
        let shift=k*8u;
        let a=(job.from_pixel>>shift)&255u;
        let b=(job.to_pixel>>shift)&255u;
        value=value|(blend_channel(a,b,w)<<shift);
    }
    result[i]=value;
}
"#;

#[derive(Clone,Copy)]
struct Job{from:[u8;4],to:[u8;4],weight:u8}
fn premultiplied(p:[u8;4])->bool{p[..3].iter().all(|&v|v<=p[3])}
fn validate(jobs:&[Job])->Result<(),String>{
    if jobs.len()>MAX_JOBS{return Err("GPU brush probe exceeds job limit".into());}
    if jobs.iter().any(|j|!premultiplied(j.from)||!premultiplied(j.to)){
        return Err("Expected premultiplied RGBA".into());
    }
    Ok(())
}
fn cpu_blend(jobs:&[Job])->Result<Vec<[u8;4]>,String>{
    validate(jobs)?;
    let mut output=Vec::new();
    output.try_reserve_exact(jobs.len()).map_err(|_|"Could not allocate CPU output")?;
    for j in jobs{
        let w=u32::from(j.weight);
        output.push(std::array::from_fn(|k|
            ((u32::from(j.from[k])*(255-w)+u32::from(j.to[k])*w+127)/255) as u8));
    }
    Ok(output)
}
// Small test-only executor. Wakers are allowed to run on a driver
// thread; park/unpark avoids busy looping and missed wakeups.
struct ThreadWake(thread::Thread);
impl Wake for ThreadWake{
    fn wake(self:Arc<Self>){self.0.unpark();}
    fn wake_by_ref(self:&Arc<Self>){self.0.unpark();}
}
fn block_on<F:Future>(future:F)->F::Output{
    let waker=Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut cx=Context::from_waker(&waker);
    let mut future=std::pin::pin!(future);
    loop{match future.as_mut().poll(&mut cx){
        Poll::Ready(v)=>return v,Poll::Pending=>thread::park(),
    }}
}
struct GpuProbe{
    device:wgpu::Device,queue:wgpu::Queue,pipeline:wgpu::ComputePipeline,
}
impl GpuProbe{
    // Adapter/device unavailability is an explicit CPU-only outcome.
    // Pipeline errors on an available adapter must fail the parity test.
    fn new()->Result<Option<Self>,String>{
        let instance=wgpu::Instance::default();
        let Some(adapter)=block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else{
            eprintln!("gpu_compute_probe SKIP: no compatible adapter; CPU only");
            return Ok(None);
        };
        let info=adapter.get_info();
        let limits=adapter.limits();
        let caps=adapter.get_downlevel_capabilities();
        if !caps.flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)||
            limits.max_storage_buffers_per_shader_stage<2||
            limits.max_storage_buffer_binding_size<(MAX_JOBS*12) as u32||
            limits.max_buffer_size<(MAX_JOBS*12) as u64||
            limits.max_compute_workgroup_size_x<GROUP||
            limits.max_compute_invocations_per_workgroup<GROUP||
            limits.max_compute_workgroups_per_dimension<(MAX_JOBS as u32).div_ceil(GROUP){
            eprintln!("gpu_compute_probe SKIP: insufficient adapter capabilities: {:?}",info);
            return Ok(None);
        }
        let desc=wgpu::DeviceDescriptor{
            label:Some("Stick isolated brush probe"),
            required_features:wgpu::Features::empty(),
            required_limits:wgpu::Limits::default(),
            ..Default::default()
        };
        let (device,queue)=match block_on(adapter.request_device(&desc,None)){
            Ok(pair)=>pair,Err(e)=>{eprintln!("gpu_compute_probe SKIP: device unavailable: {e}");return Ok(None);}
        };
        eprintln!("gpu_compute_probe adapter: {:?}, backend {:?}, type {:?}",info.name,info.backend,info.device_type);
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader=device.create_shader_module(wgpu::ShaderModuleDescriptor{
            label:Some("Stick integer RGBA interpolation"),source:wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline=device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor{
            label:Some("Stick blend probe"),layout:None,module:&shader,entry_point:"main",
            compilation_options:Default::default(),cache:None,
        });
        if let Some(e)=block_on(device.pop_error_scope()){return Err(format!("GPU pipeline validation: {e}"));}
        Ok(Some(Self{device,queue,pipeline}))
    }
    fn run(&self,jobs:&[Job])->Result<Vec<[u8;4]>,String>{
        validate(jobs)?;
        if jobs.is_empty(){return Ok(Vec::new());}
        let count=jobs.len();
        // Explicit little-endian packing, no unsafe casts or host padding.
        let mut bytes=Vec::new();
        bytes.try_reserve_exact(count*12).map_err(|_|"Could not allocate GPU input")?;
        for j in jobs{
            bytes.extend_from_slice(&j.from);
            bytes.extend_from_slice(&j.to);
            bytes.extend_from_slice(&u32::from(j.weight).to_le_bytes());
        }
        let size=(count*4) as u64;
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let input=self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor{
            label:Some("Stick probe input"),contents:&bytes,usage:wgpu::BufferUsages::STORAGE,
        });
        let output=self.device.create_buffer(&wgpu::BufferDescriptor{
            label:Some("Stick probe output"),size,usage:wgpu::BufferUsages::STORAGE|wgpu::BufferUsages::COPY_SRC,mapped_at_creation:false,
        });
        let staging=self.device.create_buffer(&wgpu::BufferDescriptor{
            label:Some("Stick probe readback"),size,usage:wgpu::BufferUsages::COPY_DST|wgpu::BufferUsages::MAP_READ,mapped_at_creation:false,
        });
        let layout=self.pipeline.get_bind_group_layout(0);
        let bindings=self.device.create_bind_group(&wgpu::BindGroupDescriptor{
            label:Some("Stick probe bindings"),layout:&layout,entries:&[
                wgpu::BindGroupEntry{binding:0,resource:input.as_entire_binding()},
                wgpu::BindGroupEntry{binding:1,resource:output.as_entire_binding()},
            ],
        });
        let mut encoder=self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor{label:Some("Stick probe commands")});
        {
            let mut pass=encoder.begin_compute_pass(&wgpu::ComputePassDescriptor{label:Some("Stick probe dispatch"),timestamp_writes:None});
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0,&bindings,&[]);
            pass.dispatch_workgroups((count as u32).div_ceil(GROUP),1,1);
        }
        encoder.copy_buffer_to_buffer(&output,0,&staging,0,size);
        self.queue.submit(Some(encoder.finish()));
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        staging.slice(..).map_async(wgpu::MapMode::Read,move |r|{let _=tx.send(r);});
        let _=self.device.poll(wgpu::Maintain::Wait);
        let memory_error=block_on(self.device.pop_error_scope());
        let validation_error=block_on(self.device.pop_error_scope());
        if let Some(e)=memory_error.or(validation_error){return Err(format!("GPU probe dispatch: {e}"));}
        rx.recv().map_err(|_|"GPU readback callback disconnected")?.map_err(|e|format!("GPU readback: {e}"))?;
        let mut result=Vec::new();
        result.try_reserve_exact(count).map_err(|_|"Could not allocate GPU result")?;
        {
            let view=staging.slice(..).get_mapped_range();
            for p in view.chunks_exact(4){result.push([p[0],p[1],p[2],p[3]]);}
        }
        staging.unmap();
        Ok(result)
    }
}
fn fixture(count:usize)->Vec<Job>{
    (0..count).map(|i|{
        let a=(i.wrapping_mul(17)%256) as u8;
        let b=(i.wrapping_mul(31).wrapping_add(127)%256) as u8;
        Job{from:[a,a/2,a/3,a],to:[b/3,b/2,b,b],weight:(i%256) as u8}
    }).collect()
}
#[test]
fn integer_blend_reference_rejects_invalid_input_and_preserves_alpha(){
    let input=[Job{from:[80,20,0,100],to:[0,0,0,0],weight:0},
        Job{from:[80,20,0,100],to:[0,0,0,0],weight:255},
        Job{from:[80,20,0,100],to:[0,0,0,0],weight:128}];
    assert_eq!(cpu_blend(&input).unwrap(),vec![[80,20,0,100],[0,0,0,0],[40,10,0,50]]);
    assert!(cpu_blend(&[Job{from:[255,0,0,1],to:[0;4],weight:1}]).is_err());
    assert!(cpu_blend(&fixture(MAX_JOBS+1)).is_err());
    assert!(cpu_blend(&fixture(256)).unwrap().into_iter().all(premultiplied));
}
#[test]
#[ignore="explicit experimental adapter/CPU parity probe"]
fn gpu_compute_probe_integer_rgba_parity(){
    let Some(gpu)=GpuProbe::new().expect("GPU pipeline initialization failed") else{
        assert_eq!(cpu_blend(&fixture(65)).unwrap().len(),65);
        return;
    };
    for n in [0,1,63,64,65,4096,MAX_JOBS]{
        let jobs=fixture(n);
        let start=Instant::now();
        let expected=cpu_blend(&jobs).unwrap();
        let cpu=start.elapsed();
        let start=Instant::now();
        let result=gpu.run(&jobs).expect("GPU dispatch failed");
        let total=start.elapsed();
        assert_eq!(result,expected,"GPU/CPU mismatch for {n} pixels");
        eprintln!("gpu_compute_probe parity OK: {n} pixels; CPU {:.3}ms; GPU end-to-end {:.3}ms; buffer payload {} bytes",
            cpu.as_secs_f64()*1000.,total.as_secs_f64()*1000.,n*20);
    }
}
