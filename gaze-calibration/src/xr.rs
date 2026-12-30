//! A head-locked 2 m fixation target. Both quads use one static swapchain
//! atlas. Only the target pose and selected tile change after upload.
use anyhow::{bail, ensure, Context, Result};
use ash::vk::{self, Handle};
use openxr as xr;
use scopeguard::guard;
use std::time::{Duration, Instant};

const SIDE: u32 = 128;
const WIDTH: u32 = 512;
const TILE_HEIGHT: u32 = 256;
const BACKGROUND: [u8; 4] = [54, 63, 72, 255];
const TEAL: [u8; 4] = [108, 225, 218, 255];
const STEREO: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Normal,
    CloseLeft,
    CloseRight,
    BothOpen,
}

const CUES: [Cue; 4] = [Cue::Normal, Cue::CloseLeft, Cue::CloseRight, Cue::BothOpen];
const HEIGHT: u32 = TILE_HEIGHT * CUES.len() as u32;

impl Cue {
    fn label(self) -> &'static str {
        match self {
            Self::Normal => "",
            Self::CloseLeft => "CLOSE LEFT EYE",
            Self::CloseRight => "CLOSE RIGHT EYE",
            Self::BothOpen => "OPEN BOTH EYES",
        }
    }

    fn top(self) -> u32 {
        self as u32 * TILE_HEIGHT
    }
}

// Five columns per glyph, low bit at the top. Keep the headset prompt
// independent of fonts installed in the host or calibration sandbox.
fn glyph(letter: u8) -> [u8; 5] {
    match letter {
        b'B' => [0x7f, 0x49, 0x49, 0x49, 0x36],
        b'C' => [0x3e, 0x41, 0x41, 0x41, 0x22],
        b'E' => [0x7f, 0x49, 0x49, 0x49, 0x41],
        b'F' => [0x7f, 0x09, 0x09, 0x09, 0x01],
        b'G' => [0x3e, 0x41, 0x49, 0x49, 0x7a],
        b'H' => [0x7f, 0x08, 0x08, 0x08, 0x7f],
        b'I' => [0x00, 0x41, 0x7f, 0x41, 0x00],
        b'L' => [0x7f, 0x40, 0x40, 0x40, 0x40],
        b'N' => [0x7f, 0x04, 0x08, 0x10, 0x7f],
        b'O' => [0x3e, 0x41, 0x41, 0x41, 0x3e],
        b'P' => [0x7f, 0x09, 0x09, 0x09, 0x06],
        b'R' => [0x7f, 0x09, 0x19, 0x29, 0x46],
        b'S' => [0x46, 0x49, 0x49, 0x49, 0x31],
        b'T' => [0x01, 0x01, 0x7f, 0x01, 0x01],
        b'Y' => [0x03, 0x04, 0x78, 0x04, 0x03],
        _ => unreachable!("unsupported cue letter"),
    }
}

fn atlas() -> Vec<u8> {
    let mut pixels = BACKGROUND.repeat((WIDTH * HEIGHT) as usize);
    let mark = texture();
    for cue in CUES {
        let offset = |x, y| 4 * ((cue.top() + y) * WIDTH + x) as usize;
        for (y, row) in mark.chunks_exact(4 * SIDE as usize).enumerate() {
            let i = offset((WIDTH - SIDE) / 2, (TILE_HEIGHT - SIDE) / 2 + y as u32);
            pixels[i..i + row.len()].copy_from_slice(row);
        }
        let text = cue.label();
        if text.is_empty() {
            continue;
        }
        // 35 pixels tall, about 1.1 degrees. Highlight the requested eye.
        const SCALE: u32 = 5;
        let left = (WIDTH - (text.len() as u32 * 6 - 1) * SCALE) / 2;
        let mut word = 0;
        for (index, letter) in text.bytes().enumerate() {
            if letter == b' ' {
                word += 1;
                continue;
            }
            let ink = if word == 1 { TEAL } else { [255; 4] };
            for (column, bits) in glyph(letter).into_iter().enumerate() {
                let x = left + (index as u32 * 6 + column as u32) * SCALE;
                for y in 0..7 * SCALE {
                    if bits & (1 << (y / SCALE)) != 0 {
                        for dx in 0..SCALE {
                            let i = offset(x + dx, 38 + y);
                            pixels[i..i + 4].copy_from_slice(&ink);
                        }
                    }
                }
            }
        }
    }
    pixels
}

fn texture() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((SIDE * SIDE * 4) as usize);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let offset = |v: u32| v as f32 + 0.5 - SIDE as f32 / 2.0;
            let r = offset(x).hypot(offset(y));
            pixels.extend_from_slice(&match r {
                r if r < 4.5 => [255, 255, 255, 255],
                r if r < 14.0 => [11, 16, 20, 255],
                r if r < 18.0 => TEAL,
                r if r < 21.0 => [11, 16, 20, 255],
                _ => BACKGROUND,
            });
        }
    }
    pixels
}

fn target_pose(yaw: f32, pitch: f32) -> xr::Posef {
    // Yaw about -Y then elevation about local X. OpenXR forward is -Z.
    let (y, w) = (-yaw.to_radians() / 2.0).sin_cos();
    let (x, v) = (pitch.to_radians() / 2.0).sin_cos();
    let (sy, cy) = yaw.to_radians().sin_cos();
    let (sp, cp) = pitch.to_radians().sin_cos();
    xr::Posef {
        orientation: xr::Quaternionf {
            x: w * x,
            y: y * v,
            z: -y * x,
            w: w * v,
        },
        position: xr::Vector3f {
            x: 2.0 * sy * cp,
            y: 2.0 * sp,
            z: -2.0 * cy * cp,
        },
    }
}

pub fn run(mut frame: impl FnMut(bool) -> Result<Option<(f32, f32, Cue)>>) -> Result<()> {
    let loader = unsafe { xr::Entry::load(&()) }.context("loading OpenXR")?;
    let mut extensions = xr::ExtensionSet::default();
    extensions.khr_vulkan_enable2 = true;
    let runtime = loader.create_instance(
        &xr::ApplicationInfo {
            application_name: "Beyond gaze calibration",
            ..Default::default()
        },
        &extensions,
        &[],
        &(),
    )?;
    let system = runtime.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
    let limits = runtime.graphics_requirements::<xr::Vulkan>(system)?;
    ensure!(
        limits.min_api_version_supported <= xr::Version::new(1, 1, 0),
        "runtime requires Vulkan newer than 1.1"
    );
    // SAFETY: the runtime selects the GPU and required Vulkan extensions.
    // The XR session and its resources drop before the Vulkan device, then
    // the instance, then the loader, including when an XR call fails.
    unsafe {
        let vk_loader = ash::Entry::load()?;
        let proc_addr = std::mem::transmute::<
            vk::PFN_vkGetInstanceProcAddr,
            xr::sys::platform::VkGetInstanceProcAddr,
        >(vk_loader.static_fn().get_instance_proc_addr);
        let app_info = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
        let info = vk::InstanceCreateInfo::default().application_info(&app_info);
        let raw = runtime
            .create_vulkan_instance(system, proc_addr, std::ptr::from_ref(&info).cast())?
            .map_err(vk::Result::from_raw)?;
        let instance = guard(
            ash::Instance::load(vk_loader.static_fn(), vk::Instance::from_raw(raw as _)),
            |i| i.destroy_instance(None),
        );
        let gpu = runtime.vulkan_graphics_device(system, raw)?;
        let physical = vk::PhysicalDevice::from_raw(gpu as _);
        let family = instance
            .get_physical_device_queue_family_properties(physical)
            .iter()
            .position(|p| p.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            .context("no Vulkan graphics queue")? as u32;
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&[1.0])];
        let info = vk::DeviceCreateInfo::default().queue_create_infos(&queues);
        let handle = runtime
            .create_vulkan_device(system, proc_addr, gpu, std::ptr::from_ref(&info).cast())?
            .map_err(vk::Result::from_raw)?;
        let device = guard(
            ash::Device::load(instance.fp_v1_0(), vk::Device::from_raw(handle as _)),
            |d| d.destroy_device(None),
        );
        let (session, mut wait, mut stream) = runtime.create_session::<xr::Vulkan>(
            system,
            &xr::vulkan::SessionCreateInfo {
                instance: raw,
                physical_device: gpu,
                device: handle,
                queue_family_index: family,
                queue_index: 0,
            },
        )?;
        let memory = instance.get_physical_device_memory_properties(physical);
        let image = upload(&session, &device, family, &memory)?;
        present(
            &runtime,
            &session,
            &mut wait,
            &mut stream,
            &image,
            &mut frame,
        )
    }
}

// SAFETY: device and family are the live graphics binding for this session.
// Upload once, wait for the copy, then release the image in the layout XR expects.
unsafe fn upload(
    session: &xr::Session<xr::Vulkan>,
    device: &ash::Device,
    family: u32,
    memory: &vk::PhysicalDeviceMemoryProperties,
) -> Result<xr::Swapchain<xr::Vulkan>> {
    let formats = session.enumerate_swapchain_formats()?;
    let format = [vk::Format::R8G8B8A8_SRGB, vk::Format::B8G8R8A8_SRGB]
        .into_iter()
        .find(|f| formats.contains(&(f.as_raw() as _)))
        .context("no sRGB swapchain format")?;
    let mut swapchain = session.create_swapchain(&xr::SwapchainCreateInfo {
        create_flags: xr::SwapchainCreateFlags::STATIC_IMAGE,
        usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
            | xr::SwapchainUsageFlags::TRANSFER_DST
            | xr::SwapchainUsageFlags::SAMPLED,
        format: format.as_raw() as _,
        sample_count: 1,
        width: WIDTH,
        height: HEIGHT,
        face_count: 1,
        array_size: 1,
        mip_count: 1,
    })?;
    let mut data = atlas();
    if format == vk::Format::B8G8R8A8_SRGB {
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
    }
    let buffer = guard(
        device.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(data.len() as u64)
                .usage(vk::BufferUsageFlags::TRANSFER_SRC),
            None,
        )?,
        |v| device.destroy_buffer(v, None),
    );
    let req = device.get_buffer_memory_requirements(*buffer);
    let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    let index = (0..memory.memory_type_count)
        .find(|&i| {
            req.memory_type_bits & (1 << i) != 0
                && memory.memory_types[i as usize]
                    .property_flags
                    .contains(host)
        })
        .context("no coherent staging memory")?;
    let allocation = guard(
        device.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .memory_type_index(index)
                .allocation_size(req.size),
            None,
        )?,
        |m| device.free_memory(m, None),
    );
    // Ensure that the bound buffer is destroyed before freeing its allocation.
    let buffer = buffer;
    device.bind_buffer_memory(*buffer, *allocation, 0)?;
    let ptr = device.map_memory(*allocation, 0, req.size, vk::MemoryMapFlags::empty())?;
    std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast(), data.len());
    device.unmap_memory(*allocation);

    let pool = guard(
        device.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(family),
            None,
        )?,
        |p| device.destroy_command_pool(p, None),
    );
    let cmds = device.allocate_command_buffers(
        &vk::CommandBufferAllocateInfo::default()
            .command_pool(*pool)
            .command_buffer_count(1),
    )?;
    let cmd = cmds[0];
    let images = swapchain.enumerate_images()?;
    let image = vk::Image::from_raw(images[swapchain.acquire_image()? as usize]);
    swapchain.wait_image(xr::Duration::INFINITE)?;
    device.begin_command_buffer(
        cmd,
        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
    )?;
    let barrier = vk::ImageMemoryBarrier::default()
        .image(image)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1)
                .level_count(1),
        );
    device.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TOP_OF_PIPE,
        vk::PipelineStageFlags::TRANSFER,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &[barrier
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)],
    );
    let copy = vk::BufferImageCopy::default()
        .image_subresource(
            vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1),
        )
        .image_extent(vk::Extent3D {
            width: WIDTH,
            height: HEIGHT,
            depth: 1,
        });
    device.cmd_copy_buffer_to_image(
        cmd,
        *buffer,
        image,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        &[copy],
    );
    device.cmd_pipeline_barrier(
        cmd,
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        vk::DependencyFlags::empty(),
        &[],
        &[],
        &[barrier
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ)],
    );
    device.end_command_buffer(cmd)?;
    let queue = device.get_device_queue(family, 0);
    device.queue_submit(
        queue,
        &[vk::SubmitInfo::default().command_buffers(&cmds)],
        vk::Fence::null(),
    )?;
    device.queue_wait_idle(queue)?;
    swapchain.release_image()?;
    Ok(swapchain)
}

fn present(
    runtime: &xr::Instance,
    session: &xr::Session<xr::Vulkan>,
    wait: &mut xr::FrameWaiter,
    stream: &mut xr::FrameStream<xr::Vulkan>,
    image: &xr::Swapchain<xr::Vulkan>,
    frame: &mut impl FnMut(bool) -> Result<Option<(f32, f32, Cue)>>,
) -> Result<()> {
    use xr::SessionState as State;
    let view = session.create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)?;
    let local =
        session.create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY)?;
    let quad = |top: u32, width: u32, height: u32, metres_per_pixel: f32| {
        xr::CompositionLayerQuad::new()
            .space(&view)
            .eye_visibility(xr::EyeVisibility::BOTH)
            .sub_image(
                xr::SwapchainSubImage::new()
                    .swapchain(image)
                    .image_rect(xr::Rect2Di {
                        offset: xr::Offset2Di {
                            x: 0,
                            y: top as i32,
                        },
                        extent: xr::Extent2Di {
                            width: width as i32,
                            height: height as i32,
                        },
                    }),
            )
            .size(xr::Extent2Df {
                width: width as f32 * metres_per_pixel,
                height: height as f32 * metres_per_pixel,
            })
    };
    // The texture's upper left corner is solid slate. Stretch it behind the
    // fixation mark to maintain constant background luminance during saccades.
    let background = quad(0, 16, 16, 20.0 / 16.0).pose(xr::Posef {
        position: xr::Vector3f {
            x: 0.0,
            y: 0.0,
            z: -3.0,
        },
        ..xr::Posef::IDENTITY
    });
    let blend = xr::EnvironmentBlendMode::OPAQUE;
    let required =
        xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID;
    let mut events = xr::EventDataBuffer::new();
    let mut running = false;
    let mut focused = false;
    let mut quitting = false;
    let mut deadline = Instant::now() + Duration::from_secs(240);
    let mut last_valid = Instant::now();
    loop {
        while let Some(event) = runtime.poll_event(&mut events)? {
            match event {
                xr::Event::SessionStateChanged(e) => {
                    focused = e.state() == State::FOCUSED;
                    match e.state() {
                        State::READY => {
                            session.begin(STEREO)?;
                            running = true;
                        }
                        State::STOPPING => {
                            session.end()?;
                            ensure!(quitting, "OpenXR session stopped during calibration");
                            return Ok(());
                        }
                        State::EXITING | State::LOSS_PENDING => bail!("OpenXR session lost"),
                        _ => {}
                    }
                }
                xr::Event::InstanceLossPending(_) => bail!("OpenXR runtime lost"),
                xr::Event::EventsLost(_) => bail!("OpenXR session events lost"),
                _ => {}
            }
        }
        ensure!(Instant::now() < deadline, "OpenXR calibration timed out");
        ensure!(
            last_valid.elapsed() < Duration::from_secs(30),
            "No focused, tracked headset for 30 seconds"
        );
        if !running {
            // OpenXR provides only polling until READY. Once running, xrWaitFrame paces us.
            std::thread::park_timeout(Duration::from_millis(10));
            continue;
        }

        let state = wait.wait()?;
        let time = state.predicted_display_time;
        let valid = !quitting
            && focused
            && state.should_render
            && view.locate(&local, time)?.location_flags.contains(required);
        if valid {
            last_valid = Instant::now();
        }
        stream.begin()?;
        if quitting {
            stream.end(time, blend, &[])?;
            continue;
        }
        match frame(valid) {
            Ok(Some((yaw, pitch, cue)))
                if state.should_render && yaw.is_finite() && pitch.is_finite() =>
            {
                // Preserve the original 14 cm per 128 pixels and target center
                // when switching prompts, even with only one eye open.
                let mark = quad(cue.top(), WIDTH, TILE_HEIGHT, 0.14 / SIDE as f32)
                    .pose(target_pose(yaw, pitch));
                stream.end(time, blend, &[&background, &mark])?;
            }
            Ok(Some((yaw, pitch, _))) => {
                stream.end(time, blend, &[])?;
                ensure!(
                    yaw.is_finite() && pitch.is_finite(),
                    "invalid calibration target"
                );
            }
            result => {
                stream.end(time, blend, &[])?;
                result?;
                session.request_exit()?;
                quitting = true;
                deadline = Instant::now() + Duration::from_secs(3);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_tiles_keep_the_same_target_and_background() {
        let data = atlas();
        assert_eq!(data.len(), (WIDTH * HEIGHT * 4) as usize);
        let pitch = WIDTH as usize * 4;
        let mark = texture();
        for (y, row) in mark.chunks_exact(4 * SIDE as usize).enumerate() {
            let i =
                (y + (TILE_HEIGHT - SIDE) as usize / 2) * pitch + 4 * (WIDTH - SIDE) as usize / 2;
            assert_eq!(&data[i..i + row.len()], row);
        }
        for (index, cue) in CUES.into_iter().enumerate() {
            assert_eq!(cue.top(), index as u32 * TILE_HEIGHT);
            let start = cue.top() as usize * pitch;
            let tile = &data[start..start + pitch * TILE_HEIGHT as usize];
            let label = &tile[..pitch * 96];
            for ink in [TEAL, [255; 4]] {
                assert_eq!(label.chunks_exact(4).any(|p| p == ink), cue != Cue::Normal);
            }
            // The prompt must leave clear space above the ring. From here
            // to the bottom all four tiles should be identical.
            let bottom = pitch * 96..tile.len();
            assert_eq!(tile[bottom.clone()], data[bottom]);
            for row in tile.chunks_exact(pitch).take(16) {
                assert!(row.chunks_exact(4).all(|p| p == BACKGROUND));
            }
        }
        if let Some(path) = std::env::var_os("GAZE_CUES_PPM") {
            let mut ppm = format!("P6\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
            for pixel in data.chunks_exact(4) {
                ppm.extend_from_slice(&pixel[..3]);
            }
            std::fs::write(path, ppm).unwrap();
        }
    }

    #[test]
    fn target_texture() {
        let pixels = texture();
        let pixel = |x: usize, y: usize| {
            let i = 4 * (x + SIDE as usize * y);
            &pixels[i..i + 4]
        };
        assert_eq!(pixel(63, 63), [255; 4]);
        assert_eq!(pixel(63, 80), [108, 225, 218, 255]);
        for y in 0..16 {
            for x in 0..16 {
                assert_eq!(pixel(x, y), BACKGROUND);
            }
        }
        assert!(pixels.chunks_exact(4).eq(pixels.chunks_exact(4).rev()));
        if let Some(path) = std::env::var_os("GAZE_PREVIEW_PPM") {
            let mut ppm = format!("P6\n{SIDE} {SIDE}\n255\n").into_bytes();
            for pixel in pixels.chunks_exact(4) {
                ppm.extend_from_slice(&pixel[..3]);
            }
            std::fs::write(path, ppm).unwrap();
        }
    }

    #[test]
    fn targets_follow_signed_angles_at_two_metres() {
        for (yaw, pitch) in [(0., 0.), (-25., 18.), (20., -15.)] {
            let pose = target_pose(yaw, pitch);
            let p = pose.position;
            let horizontal = p.x.hypot(p.z);
            assert!((horizontal.hypot(p.y) - 2.).abs() < 1e-5);
            assert!((p.x.atan2(-p.z).to_degrees() - yaw).abs() < 1e-4);
            assert!((p.y.atan2(horizontal).to_degrees() - pitch).abs() < 1e-4);
            let q = pose.orientation;
            assert!((q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w - 1.).abs() < 1e-5);
        }
    }
}
