
use std::collections::{BTreeSet, HashMap, HashSet};

use super::indexed_abi::*;
use super::ops::*;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeKey {
    Void,
    Bool,
    Int(u32, bool),
    Float(u32),
    Vector(u32, u32),
    Matrix(u32, u32),
    Array(u32, u32),
    RuntimeArray(u32),
    Image {
        sampled_ty: u32,
        dim: u32,
        depth: u32,
        arrayed: u32,
        ms: u32,
        sampled: u32,
        format: u32,
    },
    Sampler,
    SampledImage(u32),
    Struct(Vec<u32>, StructKind),
    Pointer(u32, u32),
    Function(u32, Vec<u32>),
    AccelerationStructure,
    RayQuery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StructKind {
    Plain,
    PushConstants,
    IndexedGlobals,
    PhysBufBlock(u32),
    CarryResult,
    FrexpResult(u32),
    MeshVertexBlock,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ConstKey {
    Bool(bool),
    U8(u8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    F16(u16),
    F32(u32),
    F64(u64),
    Null(u32),
}

#[derive(Default)]
pub struct Body {
    words: Vec<u32>,
    #[cfg(feature = "op-tally")]
    owners: Vec<super::op_tally::Key>,
}

impl Body {
    fn with_capacity(words: usize) -> Self {
        Self {
            words: Vec::with_capacity(words),
            #[cfg(feature = "op-tally")]
            owners: Vec::new(),
        }
    }

    #[inline]
    fn extend_from(&mut self, other: &Self) {
        self.words.extend_from_slice(&other.words);
        #[cfg(feature = "op-tally")]
        self.owners.extend_from_slice(&other.owners);
    }
}

pub struct HelperFuncState {
    fn_id: u32,
    ret_ty: u32,
    fn_ty: u32,
    control: u32,
    params: Vec<(u32, u32)>,
    entry_label: u32,
    saved_local_vars: Body,
    saved_prelude: Body,
    saved_hoisted: HashMap<(u32, u32, Vec<u32>), u32>,
    saved_hoisted_ids: HashSet<u32>,
    saved_in_block: HashMap<(u32, u32, Vec<u32>), u32>,
    saved_body: Body,
    saved_cur_label: u32,
    _tally: super::op_tally::OpGuard,
}

pub struct SpirvBuilder {
    value_types: Vec<u32>,
    capabilities: BTreeSet<u32>,
    extensions: BTreeSet<String>,
    ext_imports: Vec<(u32, String)>,
    ext_import_map: HashMap<String, u32>,
    exec_model: u32,
    entry_point_id: u32,
    entry_point_name: String,
    interface_vars: Vec<u32>,
    exec_modes: Body,
    debug_names: Body,
    annotations: Body,
    types_consts_globals: Body,
    types: HashMap<TypeKey, u32>,
    consts: HashMap<ConstKey, u32>,
    const_u32_by_id: HashMap<u32, u32>,
    const_i32_by_id: HashMap<u32, i32>,
    const_f32_by_id: HashMap<u32, u32>,
    bitcast_src: HashMap<u32, (u32, u32)>,
    undefs: HashMap<u32, u32>,
    local_vars: Body,
    /// Instructions of the current function's entry block, after its variables.
    prelude: Body,
    hoisting: bool,
    /// Ids whose value is the same everywhere in an invocation: constants, and the variables of
    /// storage classes the shader cannot write.
    invariant: HashSet<u32>,
    /// Instructions computed from invariant ids alone, emitted once in the current function's
    /// prelude: key (opcode, type, operands) to result.
    hoisted: HashMap<(u32, u32, Vec<u32>), u32>,
    hoisted_ids: HashSet<u32>,
    /// Instructions of the current block with no side effect, key (opcode, type, operands) to
    /// result: an earlier one in the same block dominates a later one.
    in_block: HashMap<(u32, u32, Vec<u32>), u32>,
    body: Body,
    helper_funcs: Body,
    pub glsl_std450: u32,
    radv_raw_desc: Option<u32>,
    vulkan_memory_model: bool,
    radv_bvh64: Option<u32>,
    push_constants_var: Option<u32>,
    indexed_globals_var: Option<u32>,
    indexed_sampler_array: Option<u32>,
    indexed_top_level_keys: Option<u32>,
    indexed_top_levels: Option<u32>,
    indexed_sampled_arrays: HashMap<(u32, u32), (u32, u32)>,
    indexed_storage_arrays: HashMap<(u32, u32), (u32, u32)>,
    cur_label: u32,
}

impl SpirvBuilder {
    pub fn new(exec_model: u32, entry_point_name: &str) -> Self {
        let mut b = Self {
            value_types: vec![0],
            capabilities: BTreeSet::new(),
            extensions: BTreeSet::new(),
            ext_imports: Vec::new(),
            ext_import_map: HashMap::new(),
            exec_model,
            entry_point_id: 0,
            entry_point_name: entry_point_name.to_string(),
            interface_vars: Vec::new(),
            exec_modes: Body::default(),
            debug_names: Body::default(),
            annotations: Body::default(),
            types_consts_globals: Body::default(),
            types: HashMap::new(),
            consts: HashMap::new(),
            const_u32_by_id: HashMap::new(),
            const_i32_by_id: HashMap::new(),
            const_f32_by_id: HashMap::new(),
            bitcast_src: HashMap::new(),
            undefs: HashMap::new(),
            local_vars: Body::default(),
            prelude: Body::default(),
            hoisting: true,
            invariant: HashSet::new(),
            hoisted: HashMap::new(),
            hoisted_ids: HashSet::new(),
            in_block: HashMap::new(),
            body: Body::default(),
            helper_funcs: Body::default(),
            cur_label: 0,
            glsl_std450: 0,
            radv_raw_desc: None,
            vulkan_memory_model: false,
            radv_bvh64: None,
            push_constants_var: None,
            indexed_globals_var: None,
            indexed_sampler_array: None,
            indexed_top_level_keys: None,
            indexed_top_levels: None,
            indexed_sampled_arrays: HashMap::new(),
            indexed_storage_arrays: HashMap::new(),
        };
        b.add_capability(CAP_SHADER);
        b.add_capability(CAP_PHYSICAL_STORAGE_BUFFER_ADDRESSES);
        b.add_capability(CAP_INT64);
        b.glsl_std450 = b.import_ext("GLSL.std.450");
        b.entry_point_id = b.alloc_id();
        b
    }

    pub fn alloc_id(&mut self) -> u32 {
        self.typed_id(0)
    }

    fn typed_id(&mut self, ty: u32) -> u32 {
        let id = self.value_types.len() as u32;
        self.value_types.push(ty);
        id
    }

    pub fn add_capability(&mut self, cap: u32) {
        self.capabilities.insert(cap);
    }

    pub fn add_extension(&mut self, ext: &str) {
        self.extensions.insert(ext.to_string());
    }

    pub fn enable_vulkan_memory_model(&mut self) {
        self.vulkan_memory_model = true;
        self.add_capability(CAP_VULKAN_MEMORY_MODEL);
        self.add_capability(CAP_VULKAN_MEMORY_MODEL_DEVICE_SCOPE);
    }

    pub fn is_vulkan_memory_model(&self) -> bool {
        self.vulkan_memory_model
    }

    pub fn import_ext(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.ext_import_map.get(name) {
            return id;
        }
        let id = self.alloc_id();
        self.ext_imports.push((id, name.to_string()));
        self.ext_import_map.insert(name.to_string(), id);
        id
    }

    pub fn radv_raw_desc_ext(&mut self) -> u32 {
        if let Some(id) = self.radv_raw_desc {
            return id;
        }
        let id = self.import_ext(RADV_RAW_DESC_EXT_NAME);
        self.radv_raw_desc = Some(id);
        id
    }

    pub fn radv_bvh64_ext(&mut self) -> u32 {
        if let Some(id) = self.radv_bvh64 {
            return id;
        }
        let id = self.import_ext(RADV_BVH64_EXT_NAME);
        self.radv_bvh64 = Some(id);
        id
    }

    pub fn add_execution_mode(&mut self, mode: u32, operands: &[u32]) {
        let mut ops = Vec::with_capacity(2 + operands.len());
        ops.push(self.entry_point_id);
        ops.push(mode);
        ops.extend_from_slice(operands);
        emit_to(&mut self.exec_modes, OP_EXECUTION_MODE, &ops);
    }

    pub fn add_interface_var(&mut self, var_id: u32) {
        if !self.interface_vars.contains(&var_id) {
            self.interface_vars.push(var_id);
        }
    }

    pub fn decorate(&mut self, target: u32, dec: u32, operands: &[u32]) {
        let mut ops = Vec::with_capacity(2 + operands.len());
        ops.push(target);
        ops.push(dec);
        ops.extend_from_slice(operands);
        emit_to(&mut self.annotations, OP_DECORATE, &ops);
    }

    pub fn member_decorate(&mut self, struct_ty: u32, member: u32, dec: u32, operands: &[u32]) {
        let mut ops = Vec::with_capacity(3 + operands.len());
        ops.push(struct_ty);
        ops.push(member);
        ops.push(dec);
        ops.extend_from_slice(operands);
        emit_to(&mut self.annotations, OP_MEMBER_DECORATE, &ops);
    }

    pub fn name(&mut self, target: u32, s: &str) {
        let words = encode_string(s);
        let mut ops = Vec::with_capacity(1 + words.len());
        ops.push(target);
        ops.extend_from_slice(&words);
        emit_to(&mut self.debug_names, OP_NAME, &ops);
    }

    pub fn ty_void(&mut self) -> u32 {
        if let Some(&id) = self.types.get(&TypeKey::Void) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_TYPE_VOID, &[id]);
        self.types.insert(TypeKey::Void, id);
        id
    }

    pub fn ty_bool(&mut self) -> u32 {
        if let Some(&id) = self.types.get(&TypeKey::Bool) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_TYPE_BOOL, &[id]);
        self.types.insert(TypeKey::Bool, id);
        id
    }

    pub fn ty_acceleration_structure(&mut self) -> u32 {
        if let Some(&id) = self.types.get(&TypeKey::AccelerationStructure) {
            return id;
        }
        self.add_capability(CAP_RAY_QUERY_KHR);
        self.add_extension("SPV_KHR_ray_query");
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_ACCELERATION_STRUCTURE_KHR,
            &[id],
        );
        self.types.insert(TypeKey::AccelerationStructure, id);
        id
    }

    pub fn ty_accel_struct(&mut self) -> u32 {
        self.ty_acceleration_structure()
    }

    pub fn ty_matrix(&mut self, col_ty: u32, col_count: u32) -> u32 {
        let key = TypeKey::Matrix(col_ty, col_count);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_MATRIX,
            &[id, col_ty, col_count],
        );
        self.types.insert(key, id);
        id
    }

    pub fn ty_mat4x3_f32(&mut self) -> u32 {
        let v3 = self.ty_vec3_f32();
        self.ty_matrix(v3, 4)
    }

    pub fn ty_ray_query(&mut self) -> u32 {
        if let Some(&id) = self.types.get(&TypeKey::RayQuery) {
            return id;
        }
        self.ty_acceleration_structure();
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_TYPE_RAY_QUERY_KHR, &[id]);
        self.types.insert(TypeKey::RayQuery, id);
        id
    }

    pub fn acceleration_structure_at(&mut self, address_u64: u32) -> u32 {
        let ty = self.ty_acceleration_structure();
        self.emit_res(
            OP_CONVERT_U_TO_ACCELERATION_STRUCTURE_KHR,
            ty,
            &[address_u64],
        )
    }

    pub fn ty_int(&mut self, width: u32, signed: bool) -> u32 {
        match width {
            8 => self.add_capability(CAP_INT8),
            16 => self.add_capability(CAP_INT16),
            64 => self.add_capability(CAP_INT64),
            _ => {}
        }
        let key = TypeKey::Int(width, signed);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_INT,
            &[id, width, u32::from(signed)],
        );
        self.types.insert(key, id);
        id
    }

    pub fn ty_u8(&mut self) -> u32 {
        self.ty_int(8, false)
    }
    pub fn ty_i8(&mut self) -> u32 {
        self.ty_int(8, true)
    }
    pub fn ty_u16(&mut self) -> u32 {
        self.ty_int(16, false)
    }
    pub fn ty_i16(&mut self) -> u32 {
        self.ty_int(16, true)
    }
    pub fn ty_u32(&mut self) -> u32 {
        self.ty_int(32, false)
    }
    pub fn ty_i32(&mut self) -> u32 {
        self.ty_int(32, true)
    }
    pub fn ty_u64(&mut self) -> u32 {
        self.ty_int(64, false)
    }
    pub fn ty_i64(&mut self) -> u32 {
        self.ty_int(64, true)
    }

    pub fn ty_float(&mut self, width: u32) -> u32 {
        match width {
            16 => self.add_capability(CAP_FLOAT16),
            64 => self.add_capability(CAP_FLOAT64),
            _ => {}
        }
        let key = TypeKey::Float(width);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_TYPE_FLOAT, &[id, width]);
        self.types.insert(key, id);
        id
    }

    pub fn ty_f16(&mut self) -> u32 {
        self.ty_float(16)
    }
    pub fn ty_f32(&mut self) -> u32 {
        self.ty_float(32)
    }
    pub fn ty_f64(&mut self) -> u32 {
        self.ty_float(64)
    }

    pub fn ty_vec(&mut self, elem_ty: u32, count: u32) -> u32 {
        let key = TypeKey::Vector(elem_ty, count);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_VECTOR,
            &[id, elem_ty, count],
        );
        self.types.insert(key, id);
        id
    }

    pub fn ty_vec2_f32(&mut self) -> u32 {
        let f = self.ty_f32();
        self.ty_vec(f, 2)
    }
    pub fn ty_vec3_f32(&mut self) -> u32 {
        let f = self.ty_f32();
        self.ty_vec(f, 3)
    }
    pub fn ty_vec4_f32(&mut self) -> u32 {
        let f = self.ty_f32();
        self.ty_vec(f, 4)
    }
    pub fn ty_uvec2(&mut self) -> u32 {
        let u = self.ty_u32();
        self.ty_vec(u, 2)
    }
    pub fn ty_uvec3(&mut self) -> u32 {
        let u = self.ty_u32();
        self.ty_vec(u, 3)
    }
    pub fn ty_uvec4(&mut self) -> u32 {
        let u = self.ty_u32();
        self.ty_vec(u, 4)
    }
    pub fn ty_uvec8(&mut self) -> u32 {
        let u = self.ty_u32();
        self.ty_vec(u, 8)
    }
    pub fn ty_ivec4(&mut self) -> u32 {
        let i = self.ty_i32();
        self.ty_vec(i, 4)
    }
    pub fn ty_f16vec2(&mut self) -> u32 {
        let h = self.ty_f16();
        self.ty_vec(h, 2)
    }

    pub fn ty_array(&mut self, elem_ty: u32, len: u32) -> u32 {
        let len_c = self.const_u32(len);
        let key = TypeKey::Array(elem_ty, len_c);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_ARRAY,
            &[id, elem_ty, len_c],
        );
        self.types.insert(key, id);
        id
    }

    pub fn ty_array_strided(&mut self, elem_ty: u32, len: u32, stride: u32) -> u32 {
        let len_c = self.const_u32(len);
        let key = TypeKey::Array(elem_ty, len_c);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_ARRAY,
            &[id, elem_ty, len_c],
        );
        self.decorate(id, DEC_ARRAY_STRIDE, &[stride]);
        self.types.insert(key, id);
        id
    }

    pub fn ty_struct(&mut self, members: Vec<u32>, kind: StructKind) -> u32 {
        let key = TypeKey::Struct(members.clone(), kind);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        let mut ops = Vec::with_capacity(1 + members.len());
        ops.push(id);
        ops.extend_from_slice(&members);
        emit_to(&mut self.types_consts_globals, OP_TYPE_STRUCT, &ops);
        self.types.insert(key, id);
        id
    }

    pub fn ty_ptr(&mut self, storage_class: u32, pointee: u32) -> u32 {
        let key = TypeKey::Pointer(storage_class, pointee);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_POINTER,
            &[id, storage_class, pointee],
        );
        self.types.insert(key, id);
        id
    }

    pub fn ty_func(&mut self, ret: u32, params: Vec<u32>) -> u32 {
        let key = TypeKey::Function(ret, params.clone());
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        let mut ops = Vec::with_capacity(2 + params.len());
        ops.push(id);
        ops.push(ret);
        ops.extend_from_slice(&params);
        emit_to(&mut self.types_consts_globals, OP_TYPE_FUNCTION, &ops);
        self.types.insert(key, id);
        id
    }

    pub fn ty_phys_buf_block(&mut self, elem_ty: u32, tag: u32) -> u32 {
        if tag & 0xfff == 1 {
            self.add_capability(CAP_STORAGE_BUFFER_8BIT_ACCESS);
        } else if tag & 0xfff == 2 {
            self.add_capability(CAP_STORAGE_BUFFER_16BIT_ACCESS);
        }
        let key = TypeKey::Struct(vec![elem_ty], StructKind::PhysBufBlock(tag));
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.ty_struct(vec![elem_ty], StructKind::PhysBufBlock(tag));
        self.decorate(id, DEC_BLOCK, &[]);
        self.member_decorate(id, 0, DEC_OFFSET, &[0]);
        if tag & READ_ONLY_BLOCK != 0 {
            self.member_decorate(id, 0, DEC_NON_WRITABLE, &[]);
        }
        id
    }

    pub fn ty_carry_result(&mut self) -> u32 {
        let u = self.ty_u32();
        self.ty_struct(vec![u, u], StructKind::CarryResult)
    }

    pub fn ty_frexp_result(&mut self, float_ty: u32, width: u32) -> u32 {
        let i = self.ty_i32();
        self.ty_struct(vec![float_ty, i], StructKind::FrexpResult(width))
    }

    pub fn push_constants_var(&mut self) -> u32 {
        if let Some(id) = self.push_constants_var {
            return id;
        }
        let u32_ty = self.ty_u32();
        let len_64 = self.const_u32(64);
        let arr_ty = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_ARRAY,
            &[arr_ty, u32_ty, len_64],
        );
        self.decorate(arr_ty, DEC_ARRAY_STRIDE, &[4]);

        let struct_ty = self.ty_struct(vec![arr_ty], StructKind::PushConstants);
        self.decorate(struct_ty, DEC_BLOCK, &[]);
        self.member_decorate(struct_ty, 0, DEC_OFFSET, &[0]);

        let ptr_ty = self.ty_ptr(SC_PUSH_CONSTANT, struct_ty);
        let var_id = self.global_var(ptr_ty, SC_PUSH_CONSTANT);
        self.name(var_id, "pc");
        self.push_constants_var = Some(var_id);
        var_id
    }

    pub fn ty_runtime_array(&mut self, elem_ty: u32) -> u32 {
        self.add_capability(CAP_RUNTIME_DESCRIPTOR_ARRAY);
        let key = TypeKey::RuntimeArray(elem_ty);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_RUNTIME_ARRAY,
            &[id, elem_ty],
        );
        self.types.insert(key, id);
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ty_image(
        &mut self,
        sampled_ty: u32,
        dim: u32,
        depth: u32,
        arrayed: u32,
        ms: u32,
        sampled: u32,
        format: u32,
    ) -> u32 {
        if dim == IMG_DIM_1D {
            if sampled == 2 {
                self.add_capability(CAP_IMAGE_1D);
            } else {
                self.add_capability(CAP_SAMPLED_1D);
            }
        }
        if dim == IMG_DIM_CUBE && arrayed != 0 {
            if sampled == 2 {
                self.add_capability(CAP_IMAGE_CUBE_ARRAY);
            } else {
                self.add_capability(CAP_SAMPLED_CUBE_ARRAY);
            }
        }
        if ms != 0 && arrayed != 0 {
            self.add_capability(CAP_IMAGE_MS_ARRAY);
        }
        if ms != 0 && sampled == 2 {
            self.add_capability(CAP_STORAGE_IMAGE_MULTISAMPLE);
        }
        let key = TypeKey::Image {
            sampled_ty,
            dim,
            depth,
            arrayed,
            ms,
            sampled,
            format,
        };
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_IMAGE,
            &[id, sampled_ty, dim, depth, arrayed, ms, sampled, format],
        );
        self.types.insert(key, id);
        id
    }

    pub fn ty_sampler(&mut self) -> u32 {
        if let Some(&id) = self.types.get(&TypeKey::Sampler) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_TYPE_SAMPLER, &[id]);
        self.types.insert(TypeKey::Sampler, id);
        id
    }

    pub fn ty_sampled_image(&mut self, img_ty: u32) -> u32 {
        let key = TypeKey::SampledImage(img_ty);
        if let Some(&id) = self.types.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_SAMPLED_IMAGE,
            &[id, img_ty],
        );
        self.types.insert(key, id);
        id
    }

    pub fn indexed_globals_var(&mut self) -> u32 {
        if let Some(id) = self.indexed_globals_var {
            return id;
        }
        let u64_ty = self.ty_u64();
        let u32_ty = self.ty_u32();
        let st = self.ty_struct(
            vec![u64_ty, u64_ty, u32_ty, u32_ty, u64_ty, u32_ty, u32_ty],
            StructKind::IndexedGlobals,
        );
        self.decorate(st, DEC_BLOCK, &[]);
        self.member_decorate(st, 0, DEC_OFFSET, &[0]);
        self.member_decorate(st, 1, DEC_OFFSET, &[8]);
        self.member_decorate(st, 2, DEC_OFFSET, &[16]);
        self.member_decorate(st, 3, DEC_OFFSET, &[20]);
        self.member_decorate(st, 4, DEC_OFFSET, &[24]);
        self.member_decorate(st, 5, DEC_OFFSET, &[32]);
        self.member_decorate(st, 6, DEC_OFFSET, &[36]);
        let ptr_ty = self.ty_ptr(SC_UNIFORM, st);
        let var_id = self.global_var(ptr_ty, SC_UNIFORM);
        self.decorate(var_id, DEC_DESCRIPTOR_SET, &[0]);
        self.decorate(var_id, DEC_BINDING, &[BINDING_GLOBALS]);
        self.name(var_id, "indexed_globals");
        self.add_interface_var(var_id);
        self.indexed_globals_var = Some(var_id);
        var_id
    }

    pub fn indexed_top_level_keys_var(&mut self) -> u32 {
        if let Some(id) = self.indexed_top_level_keys {
            return id;
        }
        let u64_ty = self.ty_u64();
        let arr_ty = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_TYPE_RUNTIME_ARRAY,
            &[arr_ty, u64_ty],
        );
        self.decorate(arr_ty, DEC_ARRAY_STRIDE, &[8]);
        let st = self.ty_struct(vec![arr_ty], StructKind::Plain);
        self.decorate(st, DEC_BLOCK, &[]);
        self.member_decorate(st, 0, DEC_OFFSET, &[0]);
        self.member_decorate(st, 0, DEC_NON_WRITABLE, &[]);
        let ptr_ty = self.ty_ptr(SC_STORAGE_BUFFER, st);
        let var_id = self.global_var(ptr_ty, SC_STORAGE_BUFFER);
        self.decorate(var_id, DEC_DESCRIPTOR_SET, &[0]);
        self.decorate(var_id, DEC_BINDING, &[BINDING_TOP_LEVEL_KEYS]);
        self.name(var_id, "indexed_top_level_keys");
        self.add_interface_var(var_id);
        self.indexed_top_level_keys = Some(var_id);
        var_id
    }

    pub fn indexed_top_levels_var(&mut self) -> u32 {
        if let Some(id) = self.indexed_top_levels {
            return id;
        }
        let accel_ty = self.ty_acceleration_structure();
        let arr_ty = self.ty_runtime_array(accel_ty);
        let ptr_ty = self.ty_ptr(SC_UNIFORM_CONSTANT, arr_ty);
        let var_id = self.global_var(ptr_ty, SC_UNIFORM_CONSTANT);
        self.decorate(var_id, DEC_DESCRIPTOR_SET, &[0]);
        self.decorate(var_id, DEC_BINDING, &[BINDING_TOP_LEVELS]);
        self.name(var_id, "indexed_top_levels");
        self.add_interface_var(var_id);
        self.indexed_top_levels = Some(var_id);
        var_id
    }

    pub fn indexed_sampler_array_var(&mut self) -> u32 {
        if let Some(id) = self.indexed_sampler_array {
            return id;
        }
        let samp_ty = self.ty_sampler();
        let arr_ty = self.ty_runtime_array(samp_ty);
        let ptr_ty = self.ty_ptr(SC_UNIFORM_CONSTANT, arr_ty);
        let var_id = self.global_var(ptr_ty, SC_UNIFORM_CONSTANT);
        self.decorate(var_id, DEC_DESCRIPTOR_SET, &[0]);
        self.decorate(var_id, DEC_BINDING, &[BINDING_SAMPLERS]);
        self.add_interface_var(var_id);
        self.indexed_sampler_array = Some(var_id);
        var_id
    }

    pub fn indexed_sampled_image_array_var(&mut self, num_class: u32, sdim: u32) -> (u32, u32) {
        if let Some(&hit) = self.indexed_sampled_arrays.get(&(num_class, sdim)) {
            return hit;
        }
        let sampled_ty = match num_class {
            NUM_U32 => self.ty_u32(),
            NUM_I32 => self.ty_i32(),
            _ => self.ty_f32(),
        };
        let (dim, arrayed, ms) = match sdim {
            SDIM_1D => (IMG_DIM_1D, 0, 0),
            SDIM_2D => (IMG_DIM_2D, 0, 0),
            SDIM_3D => (IMG_DIM_3D, 0, 0),
            SDIM_CUBE => (IMG_DIM_CUBE, 0, 0),
            SDIM_1D_ARRAY => (IMG_DIM_1D, 1, 0),
            SDIM_2D_ARRAY => (IMG_DIM_2D, 1, 0),
            SDIM_CUBE_ARRAY => (IMG_DIM_CUBE, 1, 0),
            SDIM_2DMS => (IMG_DIM_2D, 0, 1),
            SDIM_2DMS_ARRAY => (IMG_DIM_2D, 1, 1),
            _ => (IMG_DIM_2D, 0, 0),
        };
        let img_ty = self.ty_image(sampled_ty, dim, 0, arrayed, ms, 1, IMG_FMT_UNKNOWN);
        let arr_ty = self.ty_runtime_array(img_ty);
        let ptr_ty = self.ty_ptr(SC_UNIFORM_CONSTANT, arr_ty);
        let var_id = self.global_var(ptr_ty, SC_UNIFORM_CONSTANT);
        self.decorate(var_id, DEC_DESCRIPTOR_SET, &[0]);
        self.decorate(var_id, DEC_BINDING, &[sampled_binding(num_class, sdim)]);
        self.add_interface_var(var_id);
        self.indexed_sampled_arrays
            .insert((num_class, sdim), (var_id, img_ty));
        (var_id, img_ty)
    }

    pub fn indexed_storage_image_array_var(&mut self, ufam: u32, udim: u32) -> (u32, u32) {
        if let Some(&hit) = self.indexed_storage_arrays.get(&(ufam, udim)) {
            return hit;
        }
        let (sampled_ty, format) = match ufam {
            UFAM_U32_UNKNOWN => (self.ty_u32(), IMG_FMT_UNKNOWN),
            UFAM_I32_UNKNOWN => (self.ty_i32(), IMG_FMT_UNKNOWN),
            UFAM_R32UI => (self.ty_u32(), IMG_FMT_R32UI),
            UFAM_R32I => (self.ty_i32(), IMG_FMT_R32I),
            _ => (self.ty_f32(), IMG_FMT_UNKNOWN),
        };
        let (dim, arrayed, ms) = match udim {
            UDIM_1D => (IMG_DIM_1D, 0, 0),
            UDIM_2D => (IMG_DIM_2D, 0, 0),
            UDIM_3D => (IMG_DIM_3D, 0, 0),
            UDIM_1D_ARRAY => (IMG_DIM_1D, 1, 0),
            UDIM_2D_ARRAY => (IMG_DIM_2D, 1, 0),
            UDIM_2DMS => (IMG_DIM_2D, 0, 1),
            UDIM_2DMS_ARRAY => (IMG_DIM_2D, 1, 1),
            _ => (IMG_DIM_2D, 0, 0),
        };
        let img_ty = self.ty_image(sampled_ty, dim, 0, arrayed, ms, 2, format);
        let arr_ty = self.ty_runtime_array(img_ty);
        let ptr_ty = self.ty_ptr(SC_UNIFORM_CONSTANT, arr_ty);
        let var_id = self.global_var(ptr_ty, SC_UNIFORM_CONSTANT);
        self.decorate(var_id, DEC_DESCRIPTOR_SET, &[0]);
        self.decorate(var_id, DEC_BINDING, &[storage_binding(ufam, udim)]);
        self.add_interface_var(var_id);
        self.indexed_storage_arrays
            .insert((ufam, udim), (var_id, img_ty));
        (var_id, img_ty)
    }

    pub fn ty_ivec2(&mut self) -> u32 {
        let i = self.ty_i32();
        self.ty_vec(i, 2)
    }

    pub fn ty_ivec3(&mut self) -> u32 {
        let i = self.ty_i32();
        self.ty_vec(i, 3)
    }

    pub fn const_bool(&mut self, v: bool) -> u32 {
        let key = ConstKey::Bool(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_bool();
        let id = self.alloc_id();
        let op = if v {
            OP_CONSTANT_TRUE
        } else {
            OP_CONSTANT_FALSE
        };
        emit_to(&mut self.types_consts_globals, op, &[ty, id]);
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_u8(&mut self, v: u8) -> u32 {
        let key = ConstKey::U8(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_u8();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, u32::from(v)],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_u16(&mut self, v: u16) -> u32 {
        let key = ConstKey::U16(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_u16();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, u32::from(v)],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_i16(&mut self, v: i16) -> u32 {
        let key = ConstKey::I16(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_i16();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, (v as i32) as u32],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_u32(&mut self, v: u32) -> u32 {
        let key = ConstKey::U32(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_u32();
        let id = self.typed_id(ty);
        emit_to(&mut self.types_consts_globals, OP_CONSTANT, &[ty, id, v]);
        self.consts.insert(key, id);
        self.invariant.insert(id);
        self.const_u32_by_id.insert(id, v);
        id
    }

    pub fn const_u32_val(&self, id: u32) -> Option<u32> {
        self.const_u32_by_id.get(&id).copied()
    }

    pub fn const_f32_val(&self, id: u32) -> Option<u32> {
        self.const_f32_by_id.get(&id).copied()
    }

    pub fn spec_const_u32(&mut self, spec_id: u32, default_val: u32) -> u32 {
        let ty = self.ty_u32();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_SPEC_CONSTANT,
            &[ty, id, default_val],
        );
        self.invariant.insert(id);
        self.decorate(id, DEC_SPEC_ID, &[spec_id]);
        id
    }

    pub fn const_composite(&mut self, ty: u32, elems: &[u32]) -> u32 {
        let id = self.alloc_id();
        let mut ops = vec![ty, id];
        ops.extend_from_slice(elems);
        emit_to(&mut self.types_consts_globals, OP_CONSTANT_COMPOSITE, &ops);
        self.invariant.insert(id);
        id
    }

    pub fn const_i32(&mut self, v: i32) -> u32 {
        let key = ConstKey::I32(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_i32();
        let id = self.typed_id(ty);
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, v as u32],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        self.const_i32_by_id.insert(id, v);
        id
    }

    pub fn const_u64(&mut self, v: u64) -> u32 {
        let key = ConstKey::U64(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_u64();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, v as u32, (v >> 32) as u32],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_i64(&mut self, v: i64) -> u32 {
        let key = ConstKey::I64(v);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_i64();
        let id = self.alloc_id();
        let bits = v as u64;
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, bits as u32, (bits >> 32) as u32],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_f16_bits(&mut self, bits: u16) -> u32 {
        let key = ConstKey::F16(bits);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_f16();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, u32::from(bits)],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_f32(&mut self, v: f32) -> u32 {
        self.const_f32_bits(v.to_bits())
    }

    pub fn const_f32_bits(&mut self, bits: u32) -> u32 {
        let key = ConstKey::F32(bits);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_f32();
        let id = self.typed_id(ty);
        emit_to(&mut self.types_consts_globals, OP_CONSTANT, &[ty, id, bits]);
        self.consts.insert(key, id);
        self.invariant.insert(id);
        self.const_f32_by_id.insert(id, bits);
        id
    }

    pub fn const_f64_bits(&mut self, bits: u64) -> u32 {
        let key = ConstKey::F64(bits);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let ty = self.ty_f64();
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_CONSTANT,
            &[ty, id, bits as u32, (bits >> 32) as u32],
        );
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn const_null(&mut self, ty: u32) -> u32 {
        let key = ConstKey::Null(ty);
        if let Some(&id) = self.consts.get(&key) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_CONSTANT_NULL, &[ty, id]);
        self.consts.insert(key, id);
        self.invariant.insert(id);
        id
    }

    pub fn undef(&mut self, ty: u32) -> u32 {
        if let Some(&id) = self.undefs.get(&ty) {
            return id;
        }
        let id = self.alloc_id();
        emit_to(&mut self.types_consts_globals, OP_UNDEF, &[ty, id]);
        self.undefs.insert(ty, id);
        id
    }

    pub fn global_var(&mut self, ptr_ty: u32, storage_class: u32) -> u32 {
        let id = self.alloc_id();
        emit_to(
            &mut self.types_consts_globals,
            OP_VARIABLE,
            &[ptr_ty, id, storage_class],
        );
        // read-only for a whole invocation: the only `Uniform` variable is the globals block
        if matches!(storage_class, SC_INPUT | SC_UNIFORM | SC_PUSH_CONSTANT) {
            self.invariant.insert(id);
        }
        id
    }

    pub fn local_var(&mut self, elem_ty: u32) -> u32 {
        let ptr_ty = self.ty_ptr(SC_FUNCTION, elem_ty);
        let id = self.alloc_id();
        emit_to(
            &mut self.local_vars,
            OP_VARIABLE,
            &[ptr_ty, id, SC_FUNCTION],
        );
        id
    }

    pub fn local_var_init(&mut self, elem_ty: u32, init: u32) -> u32 {
        let ptr_ty = self.ty_ptr(SC_FUNCTION, elem_ty);
        let id = self.alloc_id();
        emit_to(
            &mut self.local_vars,
            OP_VARIABLE,
            &[ptr_ty, id, SC_FUNCTION, init],
        );
        id
    }

    /// The arena's base and size from the globals block. Hoisted, so loaded once per function.
    pub fn arena_and_size(&mut self) -> (u32, u32) {
        let u64_ty = self.ty_u64();
        let globals = self.indexed_globals_var();
        let member = self.ty_ptr(SC_UNIFORM, u64_ty);
        let [arena, size] = [0, 1].map(|k| {
            let at = self.const_u32(k);
            let ptr = self.access_chain(member, globals, &[at]);
            self.load(u64_ty, ptr)
        });
        (arena, size)
    }

    /// Hoisting on or off: off while building code for a function whose prelude is not this one.
    pub fn set_hoisting(&mut self, on: bool) {
        self.hoisting = on;
    }

    pub fn temp_var(&mut self, elem_ty: u32, init: u32) -> u32 {
        let id = self.local_var_init(elem_ty, init);
        self.store(id, init);
        id
    }

    pub fn emit(&mut self, op: u32, operands: &[u32]) {
        emit_to(&mut self.body, op, operands);
    }

    pub fn emit_res(&mut self, op: u32, ty: u32, operands: &[u32]) -> u32 {
        if self.hoistable(op, operands) {
            let key = (op, ty, operands.to_vec());
            if let Some(&id) = self.hoisted.get(&key) {
                return id;
            }
            let id = self.typed_id(ty);
            emit_result(&mut self.prelude, op, ty, id, operands);
            self.hoisted.insert(key, id);
            self.hoisted_ids.insert(id);
            return id;
        }
        let key = self.reusable_in_block(op, operands).then(|| (op, ty, operands.to_vec()));
        if let Some(id) = key.as_ref().and_then(|key| self.in_block.get(key)) {
            return *id;
        }
        let id = self.typed_id(ty);
        emit_result(&mut self.body, op, ty, id, operands);
        if matches!(op, OP_F_ADD | OP_F_SUB | OP_F_MUL | OP_F_DIV | OP_F_CONVERT) {
            self.decorate(id, DEC_NO_CONTRACTION, &[]);
        }
        if let Some(key) = key {
            self.in_block.insert(key, id);
        }
        id
    }

    pub fn label(&mut self, label_id: u32) {
        self.in_block.clear();
        self.emit(OP_LABEL, &[label_id]);
        self.cur_label = label_id;
    }

    pub fn enter_entry_block(&mut self, label_id: u32) {
        self.cur_label = label_id;
    }

    pub fn current_label(&self) -> u32 {
        self.cur_label
    }

    pub fn phi(&mut self, ty: u32, incoming: &[(u32, u32)]) -> u32 {
        let ops: Vec<u32> = incoming.iter().flat_map(|&(v, l)| [v, l]).collect();
        self.emit_res(OP_PHI, ty, &ops)
    }

    pub fn branch(&mut self, target: u32) {
        self.emit(OP_BRANCH, &[target]);
    }

    pub fn branch_cond(&mut self, cond: u32, true_lbl: u32, false_lbl: u32) {
        self.emit(OP_BRANCH_CONDITIONAL, &[cond, true_lbl, false_lbl]);
    }

    pub fn selection_merge(&mut self, merge_lbl: u32) {
        self.emit(OP_SELECTION_MERGE, &[merge_lbl, SELECTION_CONTROL_NONE]);
    }

    /// A selection on whether this lane is active, which the console runs under its exec mask: kept a branch,
    /// so the host writes its values under its own exec mask too and the inactive lanes keep theirs in the same
    /// registers, where a flattened one selects every value that outlives it.
    pub fn selection_merge_lanes(&mut self, merge_lbl: u32) {
        self.emit(OP_SELECTION_MERGE, &[merge_lbl, SELECTION_CONTROL_DONT_FLATTEN]);
    }

    pub fn loop_merge(&mut self, merge_lbl: u32, continue_lbl: u32) {
        self.emit(OP_LOOP_MERGE, &[merge_lbl, continue_lbl, LOOP_CONTROL_NONE]);
    }

    pub fn switch(&mut self, selector: u32, default_lbl: u32, cases: &[(u32, u32)]) {
        let mut ops = Vec::with_capacity(2 + cases.len() * 2);
        ops.push(selector);
        ops.push(default_lbl);
        for &(lit, lbl) in cases {
            ops.push(lit);
            ops.push(lbl);
        }
        self.emit(OP_SWITCH, &ops);
    }

    pub fn ret(&mut self) {
        self.emit(OP_RETURN, &[]);
    }

    pub fn ret_val(&mut self, val: u32) {
        self.emit(OP_RETURN_VALUE, &[val]);
    }

    pub fn func_call(&mut self, ret_ty: u32, fn_id: u32, args: &[u32]) -> u32 {
        let mut ops = Vec::with_capacity(1 + args.len());
        ops.push(fn_id);
        ops.extend_from_slice(args);
        self.emit_res(OP_FUNCTION_CALL, ret_ty, &ops)
    }

    pub fn unreachable(&mut self) {
        self.emit(OP_UNREACHABLE, &[]);
    }

    pub fn load(&mut self, ty: u32, ptr: u32) -> u32 {
        self.emit_res(OP_LOAD, ty, &[ptr])
    }

    pub fn load_workgroup(&mut self, ty: u32, ptr: u32) -> u32 {
        if self.vulkan_memory_model {
            self.emit_res(OP_LOAD, ty, &[ptr, MEM_ACCESS_NON_PRIVATE_POINTER])
        } else {
            self.emit_res(OP_LOAD, ty, &[ptr])
        }
    }

    pub fn load_aligned(&mut self, ty: u32, ptr: u32, align: u32) -> u32 {
        if self.vulkan_memory_model {
            self.emit_res(
                OP_LOAD,
                ty,
                &[
                    ptr,
                    MEM_ACCESS_ALIGNED | MEM_ACCESS_NON_PRIVATE_POINTER,
                    align,
                ],
            )
        } else {
            self.emit_res(OP_LOAD, ty, &[ptr, MEM_ACCESS_ALIGNED, align])
        }
    }

    pub fn store(&mut self, ptr: u32, val: u32) {
        self.emit(OP_STORE, &[ptr, val]);
    }

    pub fn store_workgroup(&mut self, ptr: u32, val: u32) {
        if self.vulkan_memory_model {
            self.emit(OP_STORE, &[ptr, val, MEM_ACCESS_NON_PRIVATE_POINTER]);
        } else {
            self.emit(OP_STORE, &[ptr, val]);
        }
    }

    pub fn store_aligned(&mut self, ptr: u32, val: u32, align: u32) {
        if self.vulkan_memory_model {
            self.emit(
                OP_STORE,
                &[
                    ptr,
                    val,
                    MEM_ACCESS_ALIGNED | MEM_ACCESS_NON_PRIVATE_POINTER,
                    align,
                ],
            );
        } else {
            self.emit(OP_STORE, &[ptr, val, MEM_ACCESS_ALIGNED, align]);
        }
    }

    /// A load other waves' stores reach at once: the driver gives a volatile access the whole
    /// device's cache scope, where a plain one sees only its own compute unit's.
    pub fn load_coherent(&mut self, ty: u32, ptr: u32, align: u32) -> u32 {
        if self.vulkan_memory_model {
            let dev = self.const_u32(SCOPE_DEVICE);
            self.emit_res(
                OP_LOAD,
                ty,
                &[
                    ptr,
                    MEM_ACCESS_ALIGNED
                        | MEM_ACCESS_MAKE_POINTER_VISIBLE
                        | MEM_ACCESS_NON_PRIVATE_POINTER,
                    align,
                    dev,
                ],
            )
        } else {
            self.emit_res(
                OP_LOAD,
                ty,
                &[ptr, MEM_ACCESS_VOLATILE | MEM_ACCESS_ALIGNED, align],
            )
        }
    }

    pub fn store_coherent(&mut self, ptr: u32, val: u32, align: u32) {
        if self.vulkan_memory_model {
            let dev = self.const_u32(SCOPE_DEVICE);
            self.emit(
                OP_STORE,
                &[
                    ptr,
                    val,
                    MEM_ACCESS_ALIGNED
                        | MEM_ACCESS_MAKE_POINTER_AVAILABLE
                        | MEM_ACCESS_NON_PRIVATE_POINTER,
                    align,
                    dev,
                ],
            );
        } else {
            self.emit(
                OP_STORE,
                &[ptr, val, MEM_ACCESS_VOLATILE | MEM_ACCESS_ALIGNED, align],
            );
        }
    }

    pub fn access_chain(&mut self, res_ptr_ty: u32, base: u32, indices: &[u32]) -> u32 {
        let mut ops = Vec::with_capacity(1 + indices.len());
        ops.push(base);
        ops.extend_from_slice(indices);
        self.emit_res(OP_ACCESS_CHAIN, res_ptr_ty, &ops)
    }

    pub fn bitcast(&mut self, dst_ty: u32, val: u32) -> u32 {
        let source_ty = self.value_types.get(val as usize).copied().unwrap_or(0);
        if source_ty == dst_ty {
            return val;
        }
        if let Some(&(source, source_ty)) = self.bitcast_src.get(&val)
            && source_ty == dst_ty
        {
            return source;
        }
        let bits = self
            .const_u32_by_id
            .get(&val)
            .copied()
            .or_else(|| self.const_f32_by_id.get(&val).copied())
            .or_else(|| self.const_i32_by_id.get(&val).map(|&v| v as u32));
        if let Some(bits) = bits {
            if self.types.get(&TypeKey::Int(32, false)) == Some(&dst_ty) {
                return self.const_u32(bits);
            }
            if self.types.get(&TypeKey::Float(32)) == Some(&dst_ty) {
                return self.const_f32_bits(bits);
            }
            if self.types.get(&TypeKey::Int(32, true)) == Some(&dst_ty) {
                return self.const_i32(bits as i32);
            }
        }
        let id = self.emit_res(OP_BITCAST, dst_ty, &[val]);
        if source_ty != 0 {
            self.bitcast_src.insert(id, (val, source_ty));
        }
        id
    }

    pub fn select(&mut self, ty: u32, cond: u32, a: u32, b: u32) -> u32 {
        self.emit_res(OP_SELECT, ty, &[cond, a, b])
    }

    pub fn composite_construct(&mut self, ty: u32, elems: &[u32]) -> u32 {
        self.emit_res(OP_COMPOSITE_CONSTRUCT, ty, elems)
    }

    pub fn composite_extract(&mut self, ty: u32, comp: u32, index: u32) -> u32 {
        self.emit_res(OP_COMPOSITE_EXTRACT, ty, &[comp, index])
    }

    pub fn composite_extract_chain(&mut self, ty: u32, comp: u32, indices: &[u32]) -> u32 {
        let mut ops = Vec::with_capacity(1 + indices.len());
        ops.push(comp);
        ops.extend_from_slice(indices);
        self.emit_res(OP_COMPOSITE_EXTRACT, ty, &ops)
    }

    /// Whether an instruction gives the same value wherever the function computes it: integer,
    /// logical and copying instructions with no side effect and no undefined behaviour, and loads
    /// through invariant pointers, all of invariant or already hoisted operands. No float arithmetic:
    /// a value is reused only where computing it again could not give other bits.
    fn hoistable(&self, op: u32, operands: &[u32]) -> bool {
        if !self.hoisting || !self.pure_shape(op, operands) {
            return false;
        }
        let ids = match op {
            OP_COMPOSITE_EXTRACT => &operands[..1],
            OP_EXT_INST => &operands[2..],
            _ => operands,
        };
        ids.iter().all(|id| self.invariant.contains(id) || self.hoisted_ids.contains(id))
    }

    /// The instructions that may be computed once for several uses: integer, logical and copying
    /// instructions with no side effect and no undefined behaviour, and plain loads.
    fn pure_shape(&self, op: u32, operands: &[u32]) -> bool {
        match op {
            OP_LOAD => operands.len() == 1,
            OP_EXT_INST => {
                operands[0] == self.glsl_std450
                    && matches!(operands[1], GLSL_U_MIN | GLSL_S_MIN | GLSL_U_MAX | GLSL_S_MAX | GLSL_S_CLAMP)
            }
            OP_ACCESS_CHAIN | OP_COMPOSITE_CONSTRUCT | OP_COMPOSITE_EXTRACT | OP_VECTOR_EXTRACT_DYNAMIC | OP_SELECT
            | OP_BITCAST | OP_U_CONVERT | OP_S_CONVERT | OP_I_ADD | OP_I_SUB | OP_I_MUL | OP_S_NEGATE | OP_NOT
            | OP_SHIFT_RIGHT_LOGICAL | OP_SHIFT_RIGHT_ARITHMETIC | OP_SHIFT_LEFT_LOGICAL | OP_BITWISE_OR
            | OP_BITWISE_XOR | OP_BITWISE_AND | OP_BITFIELD_INSERT | OP_BITFIELD_S_EXTRACT
            | OP_BITFIELD_U_EXTRACT | OP_BIT_COUNT | OP_I_EQUAL | OP_I_NOT_EQUAL | OP_U_GREATER_THAN
            | OP_S_GREATER_THAN | OP_U_GREATER_THAN_EQUAL | OP_S_GREATER_THAN_EQUAL | OP_U_LESS_THAN
            | OP_S_LESS_THAN | OP_U_LESS_THAN_EQUAL | OP_S_LESS_THAN_EQUAL | OP_LOGICAL_EQUAL
            | OP_LOGICAL_NOT_EQUAL | OP_LOGICAL_OR | OP_LOGICAL_AND | OP_LOGICAL_NOT => true,
            _ => false,
        }
    }

    /// Whether an instruction of the current block can stand for a later identical one: no side
    /// effect and a result fixed by its operands. Of float instructions only those Vulkan defines
    /// exactly: correctly rounded add, subtract, multiply and conversions to float, which the
    /// emitter always decorates `NoContraction` alike, and negation and comparisons. Not reused:
    /// loads, and float-to-integer conversions, whose result out of range is undefined, so two of
    /// them may differ.
    fn reusable_in_block(&self, op: u32, operands: &[u32]) -> bool {
        match op {
            OP_LOAD => false,
            OP_F_ADD | OP_F_SUB | OP_F_MUL | OP_F_NEGATE | OP_F_CONVERT | OP_CONVERT_S_TO_F | OP_CONVERT_U_TO_F
            | OP_IS_NAN | OP_IS_INF | OP_F_ORD_EQUAL | OP_F_UNORD_EQUAL | OP_F_ORD_NOT_EQUAL | OP_F_UNORD_NOT_EQUAL | OP_F_ORD_LESS_THAN | OP_F_UNORD_LESS_THAN
            | OP_F_ORD_GREATER_THAN | OP_F_UNORD_GREATER_THAN | OP_F_ORD_LESS_THAN_EQUAL
            | OP_F_UNORD_LESS_THAN_EQUAL | OP_F_ORD_GREATER_THAN_EQUAL | OP_F_UNORD_GREATER_THAN_EQUAL => true,
            _ => self.pure_shape(op, operands),
        }
    }

    pub fn glsl(&mut self, ty: u32, op: u32, args: &[u32]) -> u32 {
        let ext = self.glsl_std450;
        let mut ops = Vec::with_capacity(2 + args.len());
        ops.push(ext);
        ops.push(op);
        ops.extend_from_slice(args);
        let id = self.emit_res(OP_EXT_INST, ty, &ops);
        if op == GLSL_FMA {
            self.decorate(id, DEC_NO_CONTRACTION, &[]);
        }
        id
    }

    pub fn ext_inst(&mut self, ty: u32, set: u32, op: u32, args: &[u32]) -> u32 {
        let mut ops = Vec::with_capacity(2 + args.len());
        ops.push(set);
        ops.push(op);
        ops.extend_from_slice(args);
        self.emit_res(OP_EXT_INST, ty, &ops)
    }

    pub fn append_body(&mut self, body: &Body) {
        self.in_block.clear();
        self.body.extend_from(body);
    }

    pub fn take_body(&mut self) -> Body {
        self.in_block.clear();
        std::mem::take(&mut self.body)
    }

    pub fn put_body(&mut self, body: Body) {
        self.in_block.clear();
        self.body = body;
    }

    /// `name` is the function's own key in the op tally: its body is charged to it, not to the op that first called it.
    pub fn begin_helper_function(
        &mut self,
        name: &'static str,
        ret_ty: u32,
        param_tys: &[u32],
        control: u32,
    ) -> (HelperFuncState, Vec<u32>) {
        let fn_ty = self.ty_func(ret_ty, param_tys.to_vec());
        let fn_id = self.alloc_id();
        let mut params = Vec::with_capacity(param_tys.len());
        let mut param_ids = Vec::with_capacity(param_tys.len());
        for &pty in param_tys {
            let pid = self.alloc_id();
            params.push((pty, pid));
            param_ids.push(pid);
        }
        let entry_label = self.alloc_id();
        let state = HelperFuncState {
            fn_id,
            ret_ty,
            fn_ty,
            control,
            params,
            entry_label,
            saved_local_vars: std::mem::take(&mut self.local_vars),
            saved_prelude: std::mem::take(&mut self.prelude),
            saved_hoisted: std::mem::take(&mut self.hoisted),
            saved_hoisted_ids: std::mem::take(&mut self.hoisted_ids),
            saved_in_block: std::mem::take(&mut self.in_block),
            saved_body: std::mem::take(&mut self.body),
            saved_cur_label: self.cur_label,
            _tally: super::op_tally::function(name),
        };
        self.cur_label = entry_label;
        (state, param_ids)
    }

    pub fn end_helper_function(&mut self, state: HelperFuncState) -> u32 {
        emit_to(
            &mut self.helper_funcs,
            OP_FUNCTION,
            &[state.ret_ty, state.fn_id, state.control, state.fn_ty],
        );
        for &(pty, pid) in &state.params {
            emit_to(&mut self.helper_funcs, OP_FUNCTION_PARAMETER, &[pty, pid]);
        }
        emit_to(&mut self.helper_funcs, OP_LABEL, &[state.entry_label]);
        self.helper_funcs.extend_from(&self.local_vars);
        self.helper_funcs.extend_from(&self.prelude);
        self.helper_funcs.extend_from(&self.body);
        emit_to(&mut self.helper_funcs, OP_FUNCTION_END, &[]);

        self.local_vars = state.saved_local_vars;
        self.prelude = state.saved_prelude;
        self.hoisted = state.saved_hoisted;
        self.hoisted_ids = state.saved_hoisted_ids;
        self.in_block = state.saved_in_block;
        self.body = state.saved_body;
        self.cur_label = state.saved_cur_label;
        state.fn_id
    }

    pub fn finish(self, entry_label: u32) -> Vec<u32> {
        self.finish_with(entry_label, None)
    }

    pub fn finish_called(self, entry_label: u32, before: Body, after: Body) -> Vec<u32> {
        self.finish_with(entry_label, Some((before, after)))
    }

    fn finish_with(mut self, entry_label: u32, wrapper: Option<(Body, Body)>) -> Vec<u32> {
        let void_ty = self.ty_void();
        let fn_ty = self.ty_func(void_ty, vec![]);

        let mut out = Body::with_capacity(
            256 + self.types_consts_globals.words.len() + self.helper_funcs.words.len() + self.body.words.len(),
        );

        out.words.push(SPIRV_MAGIC);
        out.words.push(SPIRV_VERSION_1_6);
        out.words.push(SPIRV_GENERATOR);
        out.words.push(self.value_types.len() as u32);
        out.words.push(0);

        for &cap in &self.capabilities {
            emit_to(&mut out, OP_CAPABILITY, &[cap]);
        }

        for ext in &self.extensions {
            let words = encode_string(ext);
            emit_to(&mut out, OP_EXTENSION, &words);
        }

        for (id, name) in &self.ext_imports {
            let words = encode_string(name);
            let mut ops = Vec::with_capacity(1 + words.len());
            ops.push(*id);
            ops.extend_from_slice(&words);
            emit_to(&mut out, OP_EXT_INST_IMPORT, &ops);
        }

        let mem_model = if self.vulkan_memory_model {
            MEM_MODEL_VULKAN
        } else {
            MEM_MODEL_GLSL450
        };
        emit_to(
            &mut out,
            OP_MEMORY_MODEL,
            &[ADDR_MODEL_PHYSICAL_STORAGE_BUFFER_64, mem_model],
        );

        {
            let name_words = encode_string(&self.entry_point_name);
            let mut ops = Vec::with_capacity(2 + name_words.len() + self.interface_vars.len());
            ops.push(self.exec_model);
            ops.push(self.entry_point_id);
            ops.extend_from_slice(&name_words);
            ops.extend_from_slice(&self.interface_vars);
            emit_to(&mut out, OP_ENTRY_POINT, &ops);
        }

        out.extend_from(&self.exec_modes);
        out.extend_from(&self.debug_names);
        out.extend_from(&self.annotations);
        out.extend_from(&self.types_consts_globals);
        out.extend_from(&self.helper_funcs);
        let body_fn = match &wrapper {
            Some(_) => self.alloc_id(),
            None => self.entry_point_id,
        };
        if let Some((before, after)) = &wrapper {
            let label = self.alloc_id();
            let called = self.alloc_id();
            emit_to(
                &mut out,
                OP_FUNCTION,
                &[void_ty, self.entry_point_id, FUNC_CONTROL_NONE, fn_ty],
            );
            emit_to(&mut out, OP_LABEL, &[label]);
            out.extend_from(before);
            emit_to(&mut out, OP_FUNCTION_CALL, &[void_ty, called, body_fn]);
            out.extend_from(after);
            emit_to(&mut out, OP_FUNCTION_END, &[]);
        }
        emit_to(
            &mut out,
            OP_FUNCTION,
            &[void_ty, body_fn, FUNC_CONTROL_NONE, fn_ty],
        );
        emit_to(&mut out, OP_LABEL, &[entry_label]);
        out.extend_from(&self.local_vars);
        out.extend_from(&self.prelude);
        out.extend_from(&self.body);
        emit_to(&mut out, OP_FUNCTION_END, &[]);

        out.words[3] = self.value_types.len() as u32;
        #[cfg(feature = "op-tally")]
        let mut owners = (!out.owners.is_empty()).then_some(&mut out.owners);
        #[cfg(not(feature = "op-tally"))]
        let mut owners: Option<&mut Vec<super::op_tally::Key>> = None;
        super::dead_stores::drop_overwritten_stores(&mut out.words, owners.as_deref_mut());
        super::dead_code::drop_dead_code(&mut out.words, owners);
        #[cfg(feature = "op-tally")]
        if !out.owners.is_empty() {
            super::op_tally::record_module(&out.words, &out.owners);
        }
        out.words
    }
}

#[inline]
pub fn pack_op(opcode: u32, word_count: usize) -> u32 {
    ((word_count as u32) << 16) | (opcode & 0xFFFF)
}

#[inline]
fn emit_result(buf: &mut Body, op: u32, ty: u32, id: u32, operands: &[u32]) {
    #[cfg(feature = "op-tally")]
    if let Some(key) = super::op_tally::current() {
        buf.owners.push(key);
    }
    buf.words.extend_from_slice(&[pack_op(op, 3 + operands.len()), ty, id]);
    buf.words.extend_from_slice(operands);
}

#[inline]
fn emit_to(buf: &mut Body, opcode: u32, operands: &[u32]) {
    #[cfg(feature = "op-tally")]
    if let Some(key) = super::op_tally::current() {
        buf.owners.push(key);
    }
    buf.words.push(pack_op(opcode, 1 + operands.len()));
    buf.words.extend_from_slice(operands);
}

pub fn encode_string(s: &str) -> Vec<u32> {
    let bytes = s.as_bytes();
    let word_len = (bytes.len() + 1).div_ceil(4);
    let mut words = vec![0u32; word_len];
    for (i, &b) in bytes.iter().enumerate() {
        words[i / 4] |= u32::from(b) << (8 * (i % 4));
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A load is hoisted only from a variable no instruction, invocation or stage can write while
    /// the invocation runs. Of one the shader writes, the hoisted load would read the value from
    /// before the store (an output's or payload's initial value, not 7).
    #[test]
    fn a_load_of_memory_the_shader_can_write_is_not_hoisted() {
        let classes = [
            (SC_INPUT, true),
            (SC_UNIFORM, true),
            (SC_PUSH_CONSTANT, true),
            (SC_OUTPUT, false),
            (SC_TASK_PAYLOAD_WORKGROUP_EXT, false),
            (SC_WORKGROUP, false),
            (SC_STORAGE_BUFFER, false),
            (SC_PRIVATE, false),
        ];
        for (class, read_only) in classes {
            let mut b = SpirvBuilder::new(EXEC_MODEL_VERTEX, "main");
            let u32_ty = b.ty_u32();
            let ptr_ty = b.ty_ptr(class, u32_ty);
            let var = b.global_var(ptr_ty, class);
            let before = b.load(u32_ty, var);
            if !read_only {
                let seven = b.const_u32(7);
                b.store(var, seven);
            }
            let after = b.load(u32_ty, var);
            assert_eq!(before == after, read_only, "storage class {class}");
        }
    }

    #[test]
    fn identical_operands_with_another_result_type_are_another_value() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_VERTEX, "main");
        let (u32_ty, f32_ty, i32_ty, u16_ty, u64_ty) = (b.ty_u32(), b.ty_f32(), b.ty_i32(), b.ty_u16(), b.ty_u64());
        let var = b.local_var(u32_ty);
        let x = b.load(u32_ty, var);
        let as_float = b.emit_res(OP_BITCAST, f32_ty, &[x]);
        let as_int = b.emit_res(OP_BITCAST, i32_ty, &[x]);
        assert_ne!(as_float, as_int);
        let narrow = b.emit_res(OP_U_CONVERT, u16_ty, &[x]);
        let wide = b.emit_res(OP_U_CONVERT, u64_ty, &[x]);
        assert_ne!(narrow, wide);
        assert_eq!(b.emit_res(OP_U_CONVERT, u64_ty, &[x]), wide, "the same instruction is reused");
    }

    /// A float-to-integer conversion out of range gives an undefined value, so two of them may give
    /// two: neither is made to stand for the other.
    #[test]
    fn float_to_integer_conversions_are_each_their_own() {
        let mut b = SpirvBuilder::new(EXEC_MODEL_VERTEX, "main");
        let (f32_ty, u32_ty, i32_ty) = (b.ty_f32(), b.ty_u32(), b.ty_i32());
        let var = b.local_var(f32_ty);
        let x = b.load(f32_ty, var);
        for (op, ty) in [(OP_CONVERT_F_TO_U, u32_ty), (OP_CONVERT_F_TO_S, i32_ty)] {
            let first = b.emit_res(op, ty, &[x]);
            assert_ne!(b.emit_res(op, ty, &[x]), first);
        }
    }
}
