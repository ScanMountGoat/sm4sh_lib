use std::collections::BTreeMap;

use encase::{ShaderSize, ShaderType, StorageBuffer, UniformBuffer, internal::WriteInto};
use glam::{Mat4, Vec3, Vec4, vec2, vec4};
use sm4sh_model::{database::ShaderDatabase, texture::global_textures};
use wgpu::util::DeviceExt;

pub mod camera;
mod material;
mod model;
mod pipeline;
mod renderer;
mod shader;
mod shadergen;
mod skeleton;
mod texture;
pub mod texture_renderer;

pub use model::{Mesh, Model, load_model};
pub use renderer::Renderer;

use crate::texture::create_texture;

/// The features required by [Renderer].
pub const FEATURES: wgpu::Features = wgpu::Features::TEXTURE_COMPRESSION_BC
    .union(wgpu::Features::POLYGON_MODE_LINE)
    .union(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    .union(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
    .union(wgpu::Features::ADDRESS_MODE_CLAMP_TO_BORDER);

trait DeviceBufferExt {
    fn create_uniform_buffer<T: ShaderType + WriteInto + ShaderSize>(
        &self,
        label: &str,
        contents: &T,
    ) -> wgpu::Buffer;
}

impl DeviceBufferExt for wgpu::Device {
    fn create_uniform_buffer<T: ShaderType + WriteInto + ShaderSize>(
        &self,
        label: &str,
        data: &T,
    ) -> wgpu::Buffer {
        let mut buffer = UniformBuffer::new(Vec::new());
        buffer.write(&data).unwrap();

        // TODO: is it worth not adding COPY_DST to all buffers?
        self.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: &buffer.into_inner(),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        })
    }
}

trait QueueBufferExt {
    fn write_uniform_data<T: ShaderType + WriteInto + ShaderSize>(
        &self,
        buffer: &wgpu::Buffer,
        data: &T,
    );

    fn write_storage_data<T: ShaderType + WriteInto + ShaderSize>(
        &self,
        buffer: &wgpu::Buffer,
        data: &[T],
    );
}

impl QueueBufferExt for wgpu::Queue {
    fn write_uniform_data<T: ShaderType + WriteInto + ShaderSize>(
        &self,
        buffer: &wgpu::Buffer,
        data: &T,
    ) {
        let mut bytes = UniformBuffer::new(Vec::new());
        bytes.write(&data).unwrap();

        self.write_buffer(buffer, 0, &bytes.into_inner());
    }

    fn write_storage_data<T: ShaderType + WriteInto + ShaderSize>(
        &self,
        buffer: &wgpu::Buffer,
        data: &[T],
    ) {
        let mut bytes = StorageBuffer::new(Vec::new());
        bytes.write(&data).unwrap();

        self.write_buffer(buffer, 0, &bytes.into_inner());
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraData {
    pub view: Mat4,
    pub projection: Mat4,
    pub view_projection: Mat4,
    pub position: Vec4,
    pub width: u32,
    pub height: u32,
}

impl CameraData {
    pub fn new(
        width: u32,
        height: u32,
        translation: Vec3,
        rotation: Vec3,
        fov_y: f32,
        z_near: f32,
        z_far: f32,
    ) -> Self {
        let aspect = width as f32 / height as f32;

        let view = Mat4::from_translation(translation)
            * Mat4::from_rotation_x(rotation.x)
            * Mat4::from_rotation_y(rotation.y);

        let projection = glam::camera::rh::proj::directx::perspective(fov_y, aspect, z_near, z_far);

        let view_projection = projection * view;

        let position = view.inverse().col(3);

        Self {
            view,
            projection,
            view_projection,
            position,
            width,
            height,
        }
    }

    fn to_shader_data(self) -> shader::model::Camera {
        // Undo the view rotation without affecting translation.
        let mut view_rot_inv_billboard = self.view.inverse();
        *view_rot_inv_billboard.col_mut(3) = vec4(0.0, 0.0, 0.0, 1.0);

        // Always point up for the y-axis.
        let mut view_rot_inv_billboard_y = view_rot_inv_billboard;
        *view_rot_inv_billboard_y.col_mut(1) = vec4(0.0, 1.0, 0.0, 0.0);

        crate::shader::model::Camera {
            view: self.view,
            projection: self.projection,
            view_projection: self.view_projection,
            view_rot_inv_billboard,
            view_rot_inv_billboard_y,
            position: self.position,
            resolution: vec2(self.width as f32, self.height as f32),
        }
    }
}

pub struct SharedData {
    model_layout: wgpu::PipelineLayout,
    database: ShaderDatabase,
    default_texture: wgpu::TextureView,
    default_cube_texture: wgpu::TextureView,
    global_textures: BTreeMap<u32, wgpu::TextureView>,
}

impl SharedData {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, database: ShaderDatabase) -> Self {
        // TODO: Include database in binary?
        let default_texture = create_solid_texture(device, queue, [0u8; 4])
            .create_view(&wgpu::TextureViewDescriptor::default());

        let default_cube_texture = create_default_black_cube_texture(device, queue).create_view(
            &wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::Cube),
                ..Default::default()
            },
        );

        let global_textures = global_textures()
            .iter()
            .map(|t| {
                (
                    t.hash_id,
                    create_texture(device, queue, t).create_view(&wgpu::TextureViewDescriptor {
                        dimension: Some(if t.layers == 6 {
                            wgpu::TextureViewDimension::Cube
                        } else {
                            wgpu::TextureViewDimension::D2
                        }),
                        ..Default::default()
                    }),
                )
            })
            .collect();

        Self {
            model_layout: crate::shader::model::create_pipeline_layout(device),
            database,
            default_texture,
            default_cube_texture,
            global_textures,
        }
    }
}

fn create_solid_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    rgba: [u8; 4],
) -> wgpu::Texture {
    device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("DEFAULT"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        bytemuck::cast_slice(&[rgba; 4 * 4]),
    )
}

fn create_default_black_cube_texture(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::Texture {
    device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("DEFAULT_CUBE"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 6,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        &[0u8; 4 * 4 * 4 * 6],
    )
}
