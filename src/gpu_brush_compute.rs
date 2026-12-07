//! Experimental bounded GPU brush arithmetic probe. Compiled only for tests.
//! The production CPU renderer remains authoritative. No UI or project
//! mutation and no GPU initialization during ordinary drawing.
use eframe::egui_wgpu::wgpu;
use std::{future::Future,sync::Arc,task::{Context,Poll,Wake,Waker},thread,time::Instant};

const MAX_JOBS:usize=262_144;
const GROUP:u32=64;
const MAX_BATCH_JOBS:usize=MAX_JOBS*4;
const BUFFER_BYTES_PER_JOB:u64=20;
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
// Storage grows geometrically, never beyond the original five MiB
// payload ceiling. Bind only the used prefix, not allocated capacity.
fn buffer_capacity(current:usize,required:usize)->Result<usize,String>{
    if current>MAX_JOBS||required>MAX_JOBS{return Err("GPU brush probe exceeds capacity".into());}
    Ok(if required<=current{current}else{required.next_power_of_two().max(GROUP as usize)})
}
fn batch_ranges(count:usize,chunk:usize)->Result<impl Iterator<Item=std::ops::Range<usize>>,String>{
    if count>MAX_BATCH_JOBS||chunk==0||chunk>MAX_JOBS{return Err("Invalid GPU batch size".into());}
    Ok((0..count).step_by(chunk).map(move |start|start..(start+chunk).min(count)))
}
struct GpuBuffers{
    capacity:usize,input:wgpu::Buffer,output:wgpu::Buffer,staging:wgpu::Buffer,
}
struct GpuProbe{
    device:wgpu::Device,queue:wgpu::Queue,pipeline:wgpu::ComputePipeline,
    buffers:Option<GpuBuffers>,bytes:Vec<u8>,allocations:usize,
    adapter_kind:wgpu::DeviceType,
}
impl GpuProbe{
    // Adapter/device unavailability is an explicit CPU-only outcome.
    // Pipeline errors on an available adapter must fail the parity test.
    fn new()->Result<Option<Self>,String>{
        let instance=wgpu::Instance::default();
        let preferred=wgpu::RequestAdapterOptions::default();
        let fallback=wgpu::RequestAdapterOptions{force_fallback_adapter:true,..Default::default()};
        let Some(adapter)=block_on(instance.request_adapter(&preferred))
            .or_else(||block_on(instance.request_adapter(&fallback))) else{
            eprintln!("gpu_compute_probe SKIP: no compatible preferred or fallback adapter; CPU only");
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
        Ok(Some(Self{device,queue,pipeline,buffers:None,bytes:Vec::new(),allocations:0,adapter_kind:info.device_type}))
    }
    fn ensure_buffers(&mut self,count:usize)->Result<(),String>{
        let old=self.buffers.as_ref().map_or(0,|b|b.capacity);
        let capacity=buffer_capacity(old,count)?;
        if capacity==old{return Ok(());}
        // Drop the previous set before creating the new one. run() always
        // waits for completion and unmaps staging before another dispatch.
        self.buffers=None;
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let input=self.device.create_buffer(&wgpu::BufferDescriptor{
            label:Some("Stick persistent input"),size:(capacity*12) as u64,
            usage:wgpu::BufferUsages::STORAGE|wgpu::BufferUsages::COPY_DST,mapped_at_creation:false,
        });
        let output=self.device.create_buffer(&wgpu::BufferDescriptor{
            label:Some("Stick persistent output"),size:(capacity*4) as u64,
            usage:wgpu::BufferUsages::STORAGE|wgpu::BufferUsages::COPY_SRC,mapped_at_creation:false,
        });
        let staging=self.device.create_buffer(&wgpu::BufferDescriptor{
            label:Some("Stick persistent readback"),size:(capacity*4) as u64,
            usage:wgpu::BufferUsages::COPY_DST|wgpu::BufferUsages::MAP_READ,mapped_at_creation:false,
        });
        let memory_error=block_on(self.device.pop_error_scope());
        let validation_error=block_on(self.device.pop_error_scope());
        if let Some(e)=memory_error.or(validation_error){return Err(format!("GPU buffer allocation: {e}"));}
        self.buffers=Some(GpuBuffers{capacity,input,output,staging});
        self.allocations+=1;
        Ok(())
    }
    fn run(&mut self,jobs:&[Job])->Result<Vec<[u8;4]>,String>{
        validate(jobs)?;
        if jobs.is_empty(){return Ok(Vec::new());}
        let count=jobs.len();
        let mut result=Vec::new();
        result.try_reserve_exact(count).map_err(|_|"Could not allocate GPU result")?;
        self.bytes.clear();
        self.bytes.try_reserve_exact(count*12).map_err(|_|"Could not allocate GPU input")?;
        for j in jobs{
            self.bytes.extend_from_slice(&j.from);
            self.bytes.extend_from_slice(&j.to);
            self.bytes.extend_from_slice(&u32::from(j.weight).to_le_bytes());
        }
        self.ensure_buffers(count)?;
        let buffers=self.buffers.as_ref().ok_or("Missing GPU buffers")?;
        let size=(count*4) as u64;
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        self.queue.write_buffer(&buffers.input,0,&self.bytes);
        let layout=self.pipeline.get_bind_group_layout(0);
        let bindings=self.device.create_bind_group(&wgpu::BindGroupDescriptor{
            label:Some("Stick probe active prefix"),layout:&layout,entries:&[
                wgpu::BindGroupEntry{binding:0,resource:wgpu::BindingResource::Buffer(wgpu::BufferBinding{
                    buffer:&buffers.input,offset:0,size:std::num::NonZeroU64::new((count*12) as u64),
                })},
                wgpu::BindGroupEntry{binding:1,resource:wgpu::BindingResource::Buffer(wgpu::BufferBinding{
                    buffer:&buffers.output,offset:0,size:std::num::NonZeroU64::new(size),
                })},
            ],
        });
        let mut encoder=self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor{label:Some("Stick probe commands")});
        {
            let mut pass=encoder.begin_compute_pass(&wgpu::ComputePassDescriptor{label:Some("Stick probe dispatch"),timestamp_writes:None});
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0,&bindings,&[]);
            pass.dispatch_workgroups((count as u32).div_ceil(GROUP),1,1);
        }
        encoder.copy_buffer_to_buffer(&buffers.output,0,&buffers.staging,0,size);
        self.queue.submit(Some(encoder.finish()));
        let (tx,rx)=std::sync::mpsc::sync_channel(1);
        buffers.staging.slice(..size).map_async(wgpu::MapMode::Read,move |r|{let _=tx.send(r);});
        let _=self.device.poll(wgpu::Maintain::Wait);
        let memory_error=block_on(self.device.pop_error_scope());
        let validation_error=block_on(self.device.pop_error_scope());
        let mapped=match rx.try_recv(){
            Ok(r)=>r,
            Err(_)=>{self.buffers=None;return Err("GPU readback callback missing".into());}
        };
        if let Some(e)=memory_error.or(validation_error){
            if mapped.is_ok(){buffers.staging.unmap();}
            self.buffers=None;
            return Err(format!("GPU probe dispatch: {e}"));
        }
        if let Err(e)=mapped{self.buffers=None;return Err(format!("GPU readback: {e}"));}
        {
            let view=buffers.staging.slice(..size).get_mapped_range();
            for p in view.chunks_exact(4){result.push([p[0],p[1],p[2],p[3]]);}
        }
        buffers.staging.unmap();
        Ok(result)
    }
    // Sequential bounded chunks; independent interpolation jobs have
    // no cross-chunk dependency. No partial result is returned on failure.
    fn run_batched(&mut self,jobs:&[Job],chunk:usize)->Result<Vec<[u8;4]>,String>{
        let ranges=batch_ranges(jobs.len(),chunk)?;
        if jobs.iter().any(|j|!premultiplied(j.from)||!premultiplied(j.to)){return Err("Expected premultiplied RGBA".into());}
        let mut result=Vec::new();
        result.try_reserve_exact(jobs.len()).map_err(|_|"Could not allocate batched GPU result")?;
        for range in ranges{result.extend(self.run(&jobs[range])?);}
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
fn persistent_capacity_and_batch_plan_are_bounded(){
    assert_eq!(buffer_capacity(0,0).unwrap(),0);
    assert_eq!(buffer_capacity(0,1).unwrap(),64);
    assert_eq!(buffer_capacity(64,65).unwrap(),128);
    assert_eq!(buffer_capacity(128,1).unwrap(),128);
    assert_eq!(buffer_capacity(0,MAX_JOBS).unwrap() as u64*BUFFER_BYTES_PER_JOB,5*1024*1024);
    assert!(buffer_capacity(0,MAX_JOBS+1).is_err());
    assert_eq!(batch_ranges(0,64).unwrap().count(),0);
    assert_eq!(batch_ranges(129,64).unwrap().collect::<Vec<_>>(),vec![0..64,64..128,128..129]);
    assert!(batch_ranges(MAX_BATCH_JOBS+1,64).is_err());
    assert!(batch_ranges(1,0).is_err());
    assert!(batch_ranges(1,MAX_JOBS+1).is_err());
}
#[test]
#[ignore="explicit experimental adapter/CPU parity probe"]
fn gpu_compute_probe_integer_rgba_parity(){
    let Some(mut gpu)=GpuProbe::new().expect("GPU pipeline initialization failed") else{
        assert_eq!(cpu_blend(&fixture(65)).unwrap().len(),65);
        return;
    };
    for n in [0,1,63,64,65,4096,MAX_JOBS,1,65,4096,MAX_JOBS,0]{
        let jobs=fixture(n);
        let start=Instant::now();
        let expected=cpu_blend(&jobs).unwrap();
        let cpu=start.elapsed();
        let start=Instant::now();
        let before=gpu.allocations;
        let old_capacity=gpu.buffers.as_ref().map_or(0,|b|b.capacity);
        let result=gpu.run(&jobs).expect("GPU dispatch failed");
        let capacity=gpu.buffers.as_ref().map_or(0,|b|b.capacity);
        assert_eq!(capacity,buffer_capacity(old_capacity,n).unwrap());
        assert_eq!(gpu.allocations,before+usize::from(capacity>old_capacity));
        let total=start.elapsed();
        assert_eq!(result,expected,"GPU/CPU mismatch for {n} pixels");
        eprintln!("gpu_compute_probe parity OK: {n} pixels; adapter {:?}; CPU {:.3}ms; GPU end-to-end {:.3}ms; retained buffer payload {} bytes; allocated new set {}",
            gpu.adapter_kind,cpu.as_secs_f64()*1000.,total.as_secs_f64()*1000.,capacity as u64*BUFFER_BYTES_PER_JOB,gpu.allocations>before);
    }
    let mut jobs=fixture(MAX_JOBS+65);
    // Vary data between batches to catch stale-prefix reads.
    jobs[MAX_JOBS]=Job{from:[20,40,60,80],to:[0;4],weight:255};
    let mut expected=Vec::new();
    for range in batch_ranges(jobs.len(),MAX_JOBS).unwrap(){expected.extend(cpu_blend(&jobs[range]).unwrap());}
    let before=gpu.allocations;
    assert_eq!(gpu.run_batched(&jobs,MAX_JOBS).unwrap(),expected);
    assert_eq!(gpu.allocations,before);
    eprintln!("gpu_compute_probe batched parity OK: {} pixels, no additional buffer sets",jobs.len());
}
