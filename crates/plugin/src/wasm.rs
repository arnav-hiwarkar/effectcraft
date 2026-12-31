//! The wasmi-backed [`EffectPlugin`] (WebAssembly ABI v1 and v2, see the crate docs).

mod census;
mod pool;

use std::sync::Mutex;

use wasmi::{Config, Engine, Instance, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc, WasmParams, WasmResults};

use crate::{EffectPlugin, MIN_WASM_API_VERSION, PluginFrame, PluginManifest, PluginParams, WASM_API_VERSION};
use effectcraft_effects::plugin::{PluginHost, PluginImage};

/// Instruction budget per frame: a fixed allowance plus some per pixel. Generous for per-pixel
/// work, but a runaway loop stops instead of hanging the render.
const FUEL_BASE: u64 = 50_000_000;
const FUEL_PER_PIXEL: u64 = 20_000;
/// The most linear memory a plug-in instance may have (a 4K float frame is ~130 MB).
const MAX_MEMORY: usize = 1 << 30;
/// The most elements one table of a plug-in may hold.
const MAX_TABLE_ELEMENTS: usize = 1 << 16;
/// The longest manifest read.
const MAX_MANIFEST: i32 = 1 << 20;

/// ABI 1: one buffer.
type RenderFn = TypedFunc<(i32, i32, i32, i32, i32, f64, f64), i32>;
/// ABI 2: the same call plus the previous and next frame buffers and their layer times.
type Render2Fn = TypedFunc<(i32, i32, i32, i32, i32, f64, f64, i32, f64, i32, f64, i32), i32>;

enum Renderer {
    V1(RenderFn),
    V2(Render2Fn),
}

/// One instantiated module (renders running on several threads each take their own).
struct Inst {
    store: Store<StoreLimits>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    render: Renderer,
    last_request: usize,
}

/// An instance whose ABI version (and so its render export) is not selected yet.
struct Pending {
    store: Store<StoreLimits>,
    instance: Instance,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
}

impl Pending {
    /// A typed export by name, reporting a missing or mistyped export like [`missing`].
    fn func<P: WasmParams, R: WasmResults>(&self, name: &str) -> Result<TypedFunc<P, R>, String> {
        self.instance.get_typed_func::<P, R>(&self.store, name).map_err(|_| missing(name))
    }

    /// Select the render export for `abi`.
    fn finish(self, abi: u32) -> Result<Inst, String> {
        let render = match abi {
            1 => Renderer::V1(self.instance.get_typed_func::<_, i32>(&self.store, "ec_render").map_err(|_| missing("ec_render"))?),
            2 => Renderer::V2(self.instance.get_typed_func::<_, i32>(&self.store, "ec_render2").map_err(|_| missing("ec_render2"))?),
            v => return Err(unsupported(v as i32)),
        };
        Ok(Inst { store: self.store, memory: self.memory, alloc: self.alloc, render, last_request: 0 })
    }
}

/// The error for a missing or mistyped export.
fn missing(name: &str) -> String {
    format!("the module exports no `{name}` (or with the wrong signature)")
}

/// The error for an ABI this build does not implement.
fn unsupported(v: i32) -> String {
    format!("the module implements WebAssembly ABI {v}, this build implements ABI {MIN_WASM_API_VERSION} to {WASM_API_VERSION}")
}

/// The module's `ec_api_version`, when this build implements it.
fn abi_of(v: i32) -> Result<u32, String> {
    match u32::try_from(v) {
        Ok(v) if (MIN_WASM_API_VERSION..=WASM_API_VERSION).contains(&v) => Ok(v),
        _ => Err(unsupported(v)),
    }
}

/// The error for a wasmi or trap failure.
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Instantiate `module` in a fresh, limited store and read its memory and allocator.
fn begin(engine: &Engine, module: &Module) -> Result<Pending, String> {
    // One memory and a few small tables: a module declaring many of them would otherwise make
    // the host allocate and initialise each before an export or fuel check could refuse it.
    let limits = StoreLimitsBuilder::new().memory_size(MAX_MEMORY).memories(1).tables(4).table_elements(MAX_TABLE_ELEMENTS).instances(1).build();
    let mut store = Store::new(engine, limits);
    store.limiter(|l| l);
    store.set_fuel(FUEL_BASE).map_err(err)?;
    let linker = Linker::<StoreLimits>::new(engine);
    let instance = linker.instantiate_and_start(&mut store, module).map_err(|e| format!("instantiation failed: {e}"))?;
    let memory = instance.get_memory(&store, "memory").ok_or("the module exports no `memory`")?;
    let alloc = instance.get_typed_func::<i32, i32>(&store, "ec_alloc").map_err(|_| missing("ec_alloc"))?;
    Ok(Pending { store, instance, memory, alloc })
}

/// Instantiate `module` and select the render export for `abi`.
fn instantiate(engine: &Engine, module: &Module, abi: u32) -> Result<Inst, String> {
    begin(engine, module)?.finish(abi)
}

// Sample only the render export. The allocator shares its fuel allowance but is separate work.
fn guest_call(
    attempt: &mut Option<census::Attempt<'_>>,
    store: &mut Store<StoreLimits>,
    call: impl FnOnce(&mut Store<StoreLimits>) -> Result<i32, wasmi::Error>,
) -> Result<i32, wasmi::Error> {
    let Some(a) = attempt else { return call(store) };
    let before = store.get_fuel().ok();
    let start = std::time::Instant::now();
    let result = call(store);
    let elapsed = start.elapsed();
    let fuel = before.and_then(|n| n.checked_sub(store.get_fuel().ok()?));
    a.returned(&result, elapsed, fuel);
    result
}

/// A loaded WebAssembly effect plug-in.
pub struct WasmPlugin {
    manifest: PluginManifest,
    source: String,
    /// The WebAssembly ABI the module implements (`ec_api_version`).
    abi: u32,
    engine: Engine,
    module: Module,
    /// Idle instances.
    pool: Mutex<Vec<Inst>>,
    bounded_pool: bool,
    census: Option<Box<census::Census>>,
}

impl WasmPlugin {
    /// Load `bytes` and its manifest; errors on imports, a bad manifest or a missing export.
    pub fn new(bytes: &[u8], source: &str) -> Result<WasmPlugin, String> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(|e| format!("not a valid WebAssembly module: {e}"))?;
        if let Some(i) = module.imports().next() {
            return Err(format!("plug-ins can't import anything (the module imports `{}.{}`)", i.module(), i.name()));
        }
        let mut pending = begin(&engine, &module)?;
        let version = pending.func::<(), i32>("ec_api_version")?;
        let abi = abi_of(version.call(&mut pending.store, ()).map_err(err)?)?;
        let ptr = pending.func::<(), i32>("ec_manifest_ptr")?.call(&mut pending.store, ()).map_err(err)?;
        let len = pending.func::<(), i32>("ec_manifest_len")?.call(&mut pending.store, ()).map_err(err)?;
        if !(0..=MAX_MANIFEST).contains(&len) {
            return Err(format!("bad manifest length {len}"));
        }
        let mut text = vec![0u8; len as usize];
        pending.memory.read(&pending.store, ptr as u32 as usize, &mut text).map_err(|e| format!("manifest out of bounds: {e}"))?;
        let manifest: PluginManifest = serde_json::from_slice(&text).map_err(|e| format!("bad manifest JSON: {e}"))?;
        manifest.validate()?;
        if let Some(p) = manifest.params.iter().find(|p| p.kind.needs_v2()) {
            return Err(format!("parameter `{}`: WebAssembly plug-ins use plug-in API 1 parameter types (no point3, layer, text or hidden)", p.id));
        }
        let inst = pending.finish(abi)?;
        let census = std::env::var_os("EFFECTCRAFT_WASM_JIT_CENSUS").is_some_and(|v| v == "1").then(|| Box::new(census::Census::new(abi)));
        let bounded_pool = std::env::var_os("EFFECTCRAFT_WASM_BUFFER_POOL").is_some_and(|v| v == "1");
        Ok(WasmPlugin { manifest, source: source.to_string(), abi, engine, module, pool: Mutex::new(vec![inst]), bounded_pool, census })
    }

    /// An idle instance, or a fresh one when the pool is empty.
    fn take(&self, bytes: usize) -> Result<Inst, String> {
        if let Some(i) = self.pool.lock().ok().and_then(|mut p| {
            if !self.bounded_pool {
                return p.pop();
            }
            let index = pool::select(p.iter().map(|i| i.last_request), bytes)?;
            Some(p.remove(index))
        }) {
            return Ok(i);
        }
        instantiate(&self.engine, &self.module, self.abi)
    }

    /// Return a working instance to the pool.
    fn give_back(&self, mut inst: Inst, bytes: usize) {
        if let Ok(mut p) = self.pool.lock() {
            if self.bounded_pool {
                let idle = p.iter().map(|i| i.memory.data(&i.store).len());
                if !pool::fits(idle, inst.memory.data(&inst.store).len()) {
                    return;
                }
                inst.last_request = bytes;
            }
            p.push(inst);
        }
    }

    /// ABI 1: parameters, then the pixels; `ec_render`.
    fn render_v1(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String> {
        let n = frame.pixels.len();
        let mut attempt = self.census.as_ref().map(|c| c.attempt(n));
        let (params_bytes, _, total) = buffer_layout(params.flat.len(), n, 1)?;
        let mut inst = self.take(total)?;
        inst.store.set_fuel(FUEL_BASE + FUEL_PER_PIXEL * n as u64).map_err(err)?;
        let base = inst.alloc.call(&mut inst.store, total as i32).map_err(err)? as u32 as usize;
        // Parameters, then pixels (little-endian, as WebAssembly memory is).
        let mut buf: Vec<u8> = Vec::with_capacity(total);
        for v in params.flat {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        push_pixels(&mut buf, frame.pixels);
        inst.memory.write(&mut inst.store, base, &buf).map_err(|e| format!("ec_alloc returned a buffer out of bounds: {e}"))?;
        let px_ptr = (base + params_bytes) as i32;
        let r = match &inst.render {
            Renderer::V1(f) => guest_call(&mut attempt, &mut inst.store, |store| {
                f.call(store, (px_ptr, frame.width as i32, frame.height as i32, base as i32, params.flat.len() as i32, time, frame.scale))
            })
            .map_err(|e| format!("ec_render trapped: {e}")),
            Renderer::V2(_) => return Err("the module implements WebAssembly ABI 1 but exports ec_render2".into()),
        };
        let r = match r {
            Ok(0) => {
                inst.memory.read(&inst.store, base + params_bytes, &mut buf[params_bytes..]).map_err(err)?;
                read_pixels(&buf[params_bytes..], frame.pixels);
                Ok(())
            }
            Ok(code) => Err(format!("ec_render returned error {code}")),
            Err(e) => Err(e),
        };
        if r.is_ok() {
            self.give_back(inst, total);
            if let Some(a) = attempt {
                a.success();
            }
        }
        r
    }

    /// ABI 2: parameters, the current frame, then the previous and next frames; `ec_render2`.
    /// The neighbour buffers are always allocated (zeroed when absent), so a module can read
    /// both without a null check; `flags` says which hold real frames.
    fn render_v2(
        &self,
        frame: &mut PluginFrame,
        params: &PluginParams,
        time: f64,
        prev: Option<(f64, &PluginImage)>,
        next: Option<(f64, &PluginImage)>,
    ) -> Result<(), String> {
        let n = frame.pixels.len();
        let mut attempt = self.census.as_ref().map(|c| c.attempt(n));
        let (params_bytes, frame_bytes, total) = buffer_layout(params.flat.len(), n, 3)?;
        let prev_px = prev.map(|(t, img)| (t, img.on_grid(frame.width, frame.height, frame.origin, frame.scale)));
        let next_px = next.map(|(t, img)| (t, img.on_grid(frame.width, frame.height, frame.origin, frame.scale)));
        let prev = prev_px.as_ref().filter(|(_, px)| px.len() == n);
        let next = next_px.as_ref().filter(|(_, px)| px.len() == n);
        let mut inst = self.take(total)?;
        inst.store.set_fuel(FUEL_BASE + FUEL_PER_PIXEL * (n as u64 * 3)).map_err(err)?;
        let base = inst.alloc.call(&mut inst.store, total as i32).map_err(err)? as u32 as usize;
        let mut buf: Vec<u8> = Vec::with_capacity(total);
        for v in params.flat {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        push_pixels(&mut buf, frame.pixels);
        push_neighbour(&mut buf, prev, frame_bytes);
        push_neighbour(&mut buf, next, frame_bytes);
        inst.memory.write(&mut inst.store, base, &buf).map_err(|e| format!("ec_alloc returned a buffer out of bounds: {e}"))?;
        let px_ptr = (base + params_bytes) as i32;
        let prev_ptr = (base + params_bytes + frame_bytes) as i32;
        let next_ptr = (base + params_bytes + frame_bytes * 2) as i32;
        let flags = i32::from(prev.is_some()) | (i32::from(next.is_some()) << 1);
        let prev_time = prev.map_or(0.0, |(t, _)| *t);
        let next_time = next.map_or(0.0, |(t, _)| *t);
        let r = match &inst.render {
            Renderer::V2(f) => guest_call(&mut attempt, &mut inst.store, |store| {
                f.call(
                    store,
                    (
                        px_ptr,
                        frame.width as i32,
                        frame.height as i32,
                        base as i32,
                        params.flat.len() as i32,
                        time,
                        frame.scale,
                        prev_ptr,
                        prev_time,
                        next_ptr,
                        next_time,
                        flags,
                    ),
                )
            })
            .map_err(|e| format!("ec_render2 trapped: {e}")),
            Renderer::V1(_) => return Err("the module implements WebAssembly ABI 2 but exports ec_render".into()),
        };
        let r = match r {
            Ok(0) => {
                let mut out = vec![0u8; frame_bytes];
                inst.memory.read(&inst.store, base + params_bytes, &mut out).map_err(err)?;
                read_pixels(&out, frame.pixels);
                Ok(())
            }
            Ok(code) => Err(format!("ec_render2 returned error {code}")),
            Err(e) => Err(e),
        };
        if r.is_ok() {
            self.give_back(inst, total);
            if let Some(a) = attempt {
                a.success();
            }
        }
        r
    }
}

/// Check the entire guest buffer before selecting an instance or allocating host scratch.
fn buffer_layout(params: usize, pixels: usize, frames: usize) -> Result<(usize, usize, usize), String> {
    let params_bytes = params.saturating_mul(8);
    let frame_bytes = pixels.saturating_mul(16);
    let total = params_bytes.saturating_add(frame_bytes.saturating_mul(frames));
    if total > MAX_MEMORY {
        return Err("frame too large for a 32-bit plug-in".into());
    }
    Ok((params_bytes, frame_bytes, total))
}

/// Append pixels to the little-endian buffer the module reads.
fn push_pixels(buf: &mut Vec<u8>, px: &[[f32; 4]]) {
    for p in px {
        for c in p {
            buf.extend_from_slice(&c.to_le_bytes());
        }
    }
}

/// The neighbour's pixels, or `frame_bytes` zeroed bytes when there is no frame.
fn push_neighbour(buf: &mut Vec<u8>, neighbour: Option<&(f64, Vec<[f32; 4]>)>, frame_bytes: usize) {
    match neighbour {
        Some((_, px)) => push_pixels(buf, px),
        None => buf.resize(buf.len() + frame_bytes, 0),
    }
}

/// Read the little-endian pixels the module wrote back.
fn read_pixels(bytes: &[u8], pixels: &mut [[f32; 4]]) {
    for (px, b) in pixels.iter_mut().zip(bytes.as_chunks::<16>().0.iter()) {
        for (c, v) in px.iter_mut().zip(b.as_chunks::<4>().0.iter()) {
            *c = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        }
    }
}

/// The layer times of the frames around `time` on a `fps` grid: the frame before and after it
/// at a frame boundary, the two frames that bracket it between frames.
fn neighbour_times(time: f64, fps: f64) -> (f64, f64) {
    if !fps.is_finite() || fps <= 0.0 {
        return (time - 1.0 / 30.0, time + 1.0 / 30.0);
    }
    let step = 1.0 / fps;
    let at = time * fps;
    // Frame times are not exact in floating point: at NTSC rates `time * fps` often lands a few
    // ulps above or below an integer. Treat a near-integer as a frame boundary, so the current
    // frame is never handed back as its own neighbour.
    if (at - at.round()).abs() < 1e-6 { (time - step, time + step) } else { (at.floor() / fps, at.ceil() / fps) }
}

impl EffectPlugin for WasmPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn source(&self) -> String {
        self.source.clone()
    }

    fn reads_other_times(&self) -> bool {
        self.abi >= 2
    }

    fn render(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64) -> Result<(), String> {
        if self.abi == 1 { self.render_v1(frame, params, time) } else { self.render_v2(frame, params, time, None, None) }
    }

    fn render_v2(&self, frame: &mut PluginFrame, params: &PluginParams, time: f64, host: &dyn PluginHost) -> Result<(), String> {
        if self.abi == 1 {
            return self.render_v1(frame, params, time);
        }
        let (prev_time, next_time) = neighbour_times(time, host.frame_rate());
        let prev = host.input_at(prev_time);
        let next = host.input_at(next_time);
        let prev = prev.as_ref().map(|img| (prev_time, img));
        let next = next.as_ref().map(|img| (next_time, img));
        self.render_v2(frame, params, time, prev, next)
    }
}

#[cfg(test)]
mod tests {
    use super::{EffectPlugin, MAX_MEMORY, PluginFrame, PluginParams, WasmPlugin, buffer_layout, census, neighbour_times};
    use crate::tests::{gain_module, neighbour_module};

    #[test]
    fn buffer_layout_rejects_overflow_and_counts_both_neighbours() {
        let pixels = MAX_MEMORY / 48;
        assert!(buffer_layout(2, pixels, 3).is_ok());
        assert!(buffer_layout(3, pixels, 3).is_err());
        assert!(buffer_layout(0, pixels + 1, 3).is_err());
        assert!(buffer_layout(0, usize::MAX / 48 + 1, 3).is_err());
        assert!(buffer_layout(usize::MAX / 8 + 1, 1, 1).is_err());
    }

    #[test]
    fn bounded_pool_discards_trapped_instance_after_size_selection() {
        let module = gain_module("org.test.pool", "local.get $t f64.const 0.5 f64.gt if unreachable end");
        let mut plugin = WasmPlugin::new(module.as_bytes(), "pool").unwrap();
        plugin.bounded_pool = true;
        let params = PluginParams { manifest: plugin.manifest(), flat: &[0.5, 0.0, 0.0, 0.0, 1.0], texts: &[] };
        let render = |pixels: &mut [[f32; 4]], time| {
            let mut frame = PluginFrame { width: pixels.len() as u32, height: 1, pixels, scale: 1.0, origin: [0.0; 2], layer_size: [2.0, 1.0] };
            plugin.render(&mut frame, &params, time)
        };
        let input = [0.75, 0.5, 0.25, 1.0];
        let mut small = [input];
        render(&mut small, 0.0).unwrap();
        let held = plugin.take(0).unwrap();
        let small_request = held.last_request;
        let mut large = [input; 2];
        render(&mut large, 0.0).unwrap();
        plugin.give_back(held, small_request);
        let before_trap = large;
        assert!(render(&mut large, 1.0).is_err());
        assert_eq!(large, before_trap);
        let idle = plugin.pool.lock().unwrap();
        assert_eq!(idle.len(), 1);
        assert_eq!(idle[0].last_request, small_request);
    }

    #[test]
    fn shadow_counts_real_repeats_and_revokes_them_on_a_late_trap() {
        let trap = gain_module("org.test.census", "local.get $t f64.const 0.5 f64.gt if unreachable end");
        for module in [trap, neighbour_module("org.test.census2")] {
            let mut reference = WasmPlugin::new(module.as_bytes(), "reference").unwrap();
            reference.census = None;
            let mut observed = WasmPlugin::new(module.as_bytes(), "observed").unwrap();
            observed.census = Some(Box::new(census::Census::new(observed.abi)));
            let census = observed.census.as_ref().unwrap();
            let render = |plugin: &WasmPlugin, time| {
                let flat: &[f64] = if plugin.abi == 1 { &[0.5, 0.0, 0.0, 0.0, 1.0] } else { &[] };
                let params = PluginParams { manifest: plugin.manifest(), flat, texts: &[] };
                let mut px = [[0.75, -0.0, 0.5, 1.0]];
                let mut frame = PluginFrame { width: 1, height: 1, pixels: &mut px, scale: 1.0, origin: [0.0; 2], layer_size: [1.0; 2] };
                (plugin.render(&mut frame, &params, time), px[0].map(f32::to_bits))
            };
            for time in [0.0, 0.5, 1.0, 0.0] {
                let output = render(&observed, time);
                assert_eq!(output, render(&reference, time));
                assert_eq!(output.0.is_err(), observed.abi == 1 && time > 0.5);
                if output.0.is_err() {
                    assert_eq!(output.1, [0.75, -0.0, 0.5, 1.0].map(f32::to_bits));
                }
                if time == 0.5 {
                    assert_eq!(census.eligible_repeats(), 1);
                }
            }
            assert_eq!(census.eligible_repeats(), if observed.abi == 1 { 0 } else { 3 });
        }
    }

    /// NTSC frame times do not multiply back exactly; every frame boundary must still get the
    /// frames either side of it, never the frame itself.
    #[test]
    fn frame_boundaries_get_their_neighbours_at_ntsc_rates() {
        let fps = 24000.0 / 1001.0;
        for n in 0..2400 {
            // 24000/1001 fps at 254 016 000 000 ticks/s, as `Tick` stores it.
            let time = (n * 10_594_584_000_i64) as f64 / 254_016_000_000.0;
            let (prev, next) = neighbour_times(time, fps);
            assert!((prev - (time - 1.0 / fps)).abs() < 1e-9, "frame {n}: prev {prev}, current {time}");
            assert!((next - (time + 1.0 / fps)).abs() < 1e-9, "frame {n}: next {next}, current {time}");
        }
    }
}
