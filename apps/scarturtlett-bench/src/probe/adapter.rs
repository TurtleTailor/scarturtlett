//! `scarturtlett-bench probe` without a subcommand: what each GPU adapter offers and
//! how much video memory the system lets this process use.
//!
//! The adapters are listed by DXGI, high-performance GPUs first, and software
//! adapters are skipped. Memory budgets come from `IDXGIAdapter3`. The
//! capabilities come from a Direct3D 12 device made at feature level 12_0.
//!
//! A query that the installed D3D12 runtime does not know is not an error: the
//! answer is [`Tri::Unknown`] (or 0 / false for the other fields). If a device
//! cannot be made for an adapter, that adapter is still reported with its DXGI
//! fields, and a warning goes to stderr.
//!
//! Exit codes: 0 when the report was printed, 1 when DXGI itself failed.

use std::fmt::Write as _;
use std::process::ExitCode;

use anyhow::anyhow;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D_SHADER_MODEL, D3D_SHADER_MODEL_5_1, D3D_SHADER_MODEL_6_0, D3D_SHADER_MODEL_6_1,
    D3D_SHADER_MODEL_6_2, D3D_SHADER_MODEL_6_3, D3D_SHADER_MODEL_6_4, D3D_SHADER_MODEL_6_5,
    D3D_SHADER_MODEL_6_6, D3D_SHADER_MODEL_6_7, D3D_SHADER_MODEL_6_8, D3D_SHADER_MODEL_6_9,
    D3D12_FEATURE, D3D12_FEATURE_ARCHITECTURE1, D3D12_FEATURE_D3D12_OPTIONS,
    D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_ARCHITECTURE1,
    D3D12_FEATURE_DATA_D3D12_OPTIONS, D3D12_FEATURE_DATA_D3D12_OPTIONS7,
    D3D12_FEATURE_DATA_D3D12_OPTIONS16, D3D12_FEATURE_DATA_SHADER_MODEL,
    D3D12_FEATURE_SHADER_MODEL, D3D12CreateDevice, ID3D12Device,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_ERROR_NOT_FOUND, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, DXGI_MEMORY_SEGMENT_GROUP,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter1, IDXGIAdapter3, IDXGIFactory6,
};
use windows::core::Interface;

const MIB: u64 = 1024 * 1024;

/// A yes/no answer that can also be "the runtime does not know the question".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    /// The adapter has the feature.
    Yes,
    /// The adapter does not have the feature.
    No,
    /// The runtime could not answer, because it does not know the query.
    Unknown,
}

/// What `probe` found out about one hardware adapter. Sizes are in MiB, written
/// `MB` as everywhere else in this project.
#[derive(Debug, Clone, PartialEq)]
pub struct AdapterReport {
    /// The adapter's name, as DXGI gives it.
    pub name: String,
    /// PCI vendor id, for example `0x10DE` for NVIDIA.
    pub vendor_id: u32,
    /// Video memory that belongs to the adapter alone.
    pub dedicated_mb: u64,
    /// How much local (on-board) video memory the system lets this process use.
    pub local_budget_mb: u64,
    /// Local video memory this process uses now.
    pub local_in_use_mb: u64,
    /// How much non-local (shared system) memory the system lets this process
    /// use for the adapter.
    pub non_local_budget_mb: u64,
    /// Whether the CPU can write straight into video memory (GPU upload heap).
    pub gpu_upload_heap: Tri,
    /// Tiled resources tier, 0 when they are not supported.
    pub tiled_resources_tier: u32,
    /// Whether the adapter shares memory with the CPU (unified memory).
    pub uma: bool,
    /// Whether the adapter supports mesh shaders.
    pub mesh_shaders: bool,
    /// The highest shader model the adapter supports, for example `6.8`.
    pub highest_shader_model: String,
}

/// Runs the command and returns the process exit code.
pub fn run() -> ExitCode {
    match probe() {
        Ok(reports) => {
            print!("{}", render(&reports));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("scarturtlett-bench probe: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Reports on every hardware adapter, the high-performance GPU first.
///
/// Fails only if DXGI cannot list the adapters. Whatever else cannot be
/// learned about an adapter is left at its "unknown" value in its report.
pub fn probe() -> anyhow::Result<Vec<AdapterReport>> {
    // SAFETY: plain COM calls; every pointer passed is to a live local.
    let factory: IDXGIFactory6 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
        .map_err(|error| anyhow!("cannot create the DXGI factory: {error}"))?;
    let mut reports = Vec::new();
    for index in 0.. {
        // SAFETY: as above.
        let adapter: IDXGIAdapter1 = match unsafe {
            factory.EnumAdapterByGpuPreference(index, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        } {
            Ok(adapter) => adapter,
            Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(error) => return Err(anyhow!("cannot list the GPU adapters: {error}")),
        };
        // SAFETY: as above.
        let desc = unsafe { adapter.GetDesc1() }
            .map_err(|error| anyhow!("cannot describe GPU adapter {index}: {error}"))?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        reports.push(report_of(&adapter, &desc));
    }
    Ok(reports)
}

/// The report of one adapter: DXGI fields first, then whatever a D3D12 device
/// can tell.
fn report_of(adapter: &IDXGIAdapter1, desc: &DXGI_ADAPTER_DESC1) -> AdapterReport {
    let name = adapter_name(&desc.Description);
    let (local_budget_mb, local_in_use_mb) =
        video_memory(adapter, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &name);
    let (non_local_budget_mb, _) =
        video_memory(adapter, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &name);
    let mut report = AdapterReport {
        vendor_id: desc.VendorId,
        dedicated_mb: desc.DedicatedVideoMemory as u64 / MIB,
        local_budget_mb,
        local_in_use_mb,
        non_local_budget_mb,
        gpu_upload_heap: Tri::Unknown,
        tiled_resources_tier: 0,
        uma: false,
        mesh_shaders: false,
        highest_shader_model: "unknown".to_owned(),
        name,
    };
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: `adapter` is a live COM object and `device` a live local.
    match unsafe { D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_12_0, &mut device) } {
        Ok(()) => match device {
            Some(device) => fill_from_device(&mut report, &device),
            None => eprintln!(
                "scarturtlett-bench probe: no D3D12 device for {}; capabilities left unknown",
                report.name
            ),
        },
        Err(error) => eprintln!(
            "scarturtlett-bench probe: cannot create a D3D12 device on {} at feature level 12_0 \
             ({error}); capabilities left unknown",
            report.name
        ),
    }
    report
}

/// Fills the capability fields. A query that fails leaves its field as it was.
fn fill_from_device(report: &mut AdapterReport, device: &ID3D12Device) {
    if let Ok(options) = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS>(device) {
        report.tiled_resources_tier = u32::try_from(options.TiledResourcesTier.0).unwrap_or(0);
    }
    if let Ok(options) = query::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>(device) {
        report.mesh_shaders = options.MeshShaderTier.0 > 0;
    }
    // Node 0 is the only node on a single adapter, which is every adapter here.
    if let Ok(architecture) = query::<D3D12_FEATURE_DATA_ARCHITECTURE1>(device) {
        report.uma = architecture.UMA.as_bool();
    }
    // A runtime that predates this query fails the call; that is "unknown",
    // not "no".
    report.gpu_upload_heap = match query::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>(device) {
        Ok(options) if options.GPUUploadHeapSupported.as_bool() => Tri::Yes,
        Ok(_) => Tri::No,
        Err(_) => Tri::Unknown,
    };
    if let Some(model) = highest_shader_model(device) {
        report.highest_shader_model = shader_model_text(model.0);
    }
}

/// A `D3D12_FEATURE_DATA_*` structure and the feature it answers.
trait FeatureData: Default + Copy {
    const FEATURE: D3D12_FEATURE;
}

macro_rules! feature_data {
    ($($data:ty => $feature:expr),+ $(,)?) => {
        $(impl FeatureData for $data {
            const FEATURE: D3D12_FEATURE = $feature;
        })+
    };
}

feature_data! {
    D3D12_FEATURE_DATA_D3D12_OPTIONS => D3D12_FEATURE_D3D12_OPTIONS,
    D3D12_FEATURE_DATA_D3D12_OPTIONS7 => D3D12_FEATURE_D3D12_OPTIONS7,
    D3D12_FEATURE_DATA_D3D12_OPTIONS16 => D3D12_FEATURE_D3D12_OPTIONS16,
    D3D12_FEATURE_DATA_ARCHITECTURE1 => D3D12_FEATURE_ARCHITECTURE1,
    D3D12_FEATURE_DATA_SHADER_MODEL => D3D12_FEATURE_SHADER_MODEL,
}

/// Asks the device about one feature, starting from `T::default()`.
fn query<T: FeatureData>(device: &ID3D12Device) -> windows::core::Result<T> {
    query_from(device, T::default())
}

/// Asks the device about one feature; `data` is what is passed in, for the
/// queries that read their input.
fn query_from<T: FeatureData>(device: &ID3D12Device, mut data: T) -> windows::core::Result<T> {
    let size = u32::try_from(size_of::<T>()).expect("feature data is small");
    // SAFETY: `T::FEATURE` names the structure `T` (see `feature_data!`), and
    // `data` is a live, writable `T` of `size` bytes.
    unsafe { device.CheckFeatureSupport(T::FEATURE, (&raw mut data).cast(), size) }?;
    Ok(data)
}

/// The highest shader model the device supports. The query fails for a model
/// the runtime has never heard of, so the newest known models are tried first.
fn highest_shader_model(device: &ID3D12Device) -> Option<D3D_SHADER_MODEL> {
    const NEWEST_FIRST: [D3D_SHADER_MODEL; 11] = [
        D3D_SHADER_MODEL_6_9,
        D3D_SHADER_MODEL_6_8,
        D3D_SHADER_MODEL_6_7,
        D3D_SHADER_MODEL_6_6,
        D3D_SHADER_MODEL_6_5,
        D3D_SHADER_MODEL_6_4,
        D3D_SHADER_MODEL_6_3,
        D3D_SHADER_MODEL_6_2,
        D3D_SHADER_MODEL_6_1,
        D3D_SHADER_MODEL_6_0,
        D3D_SHADER_MODEL_5_1,
    ];
    NEWEST_FIRST.into_iter().find_map(|model| {
        let asked = D3D12_FEATURE_DATA_SHADER_MODEL {
            HighestShaderModel: model,
        };
        query_from(device, asked)
            .ok()
            .map(|answer| answer.HighestShaderModel)
    })
}

/// `0x66` is shader model 6.6: the major version is the high nibble.
fn shader_model_text(value: i32) -> String {
    format!("{}.{}", value >> 4, value & 0xF)
}

/// The budget and the use of one memory segment group, in MiB. A failed query
/// gives zeros and a warning, so the adapter is still reported.
fn video_memory(
    adapter: &IDXGIAdapter1,
    group: DXGI_MEMORY_SEGMENT_GROUP,
    name: &str,
) -> (u64, u64) {
    let answer = adapter.cast::<IDXGIAdapter3>().and_then(|adapter3| {
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: `info` is a live, writable local.
        unsafe { adapter3.QueryVideoMemoryInfo(0, group, &mut info) }.map(|()| info)
    });
    match answer {
        Ok(info) => (info.Budget / MIB, info.CurrentUsage / MIB),
        Err(error) => {
            eprintln!("scarturtlett-bench probe: no video memory budget for {name} ({error})");
            (0, 0)
        }
    }
}

/// The text of a DXGI description: UTF-16 up to the first NUL.
fn adapter_name(description: &[u16]) -> String {
    let end = description
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(description.len());
    String::from_utf16_lossy(&description[..end])
}

/// Renders the reports as Markdown, one section per adapter.
pub fn render(reports: &[AdapterReport]) -> String {
    let mut out = String::from("# GPU adapters\n");
    if reports.is_empty() {
        out.push_str("\nNo hardware GPU adapter found.\n");
    }
    for report in reports {
        out.push_str(&render_adapter(report));
    }
    out
}

fn render_adapter(report: &AdapterReport) -> String {
    let mut out = format!("\n## {}\n\n", report.name);
    let lines = [
        format!("Vendor ID: 0x{:04X}", report.vendor_id),
        format!("Dedicated video memory: {} MB", report.dedicated_mb),
        format!(
            "Local memory: budget {} MB, in use by this process {} MB",
            report.local_budget_mb, report.local_in_use_mb
        ),
        format!("Non-local memory: budget {} MB", report.non_local_budget_mb),
        format!("Unified memory (UMA): {}", yes_no(report.uma)),
        format!(
            "GPU upload heap: {}",
            match report.gpu_upload_heap {
                Tri::Yes => "yes",
                Tri::No => "no",
                Tri::Unknown => "unknown (runtime does not report it)",
            }
        ),
        format!(
            "Tiled resources tier: {}",
            match report.tiled_resources_tier {
                0 => "not supported".to_owned(),
                tier => tier.to_string(),
            }
        ),
        format!("Mesh shaders: {}", yes_no(report.mesh_shaders)),
        format!("Highest shader model: {}", report.highest_shader_model),
    ];
    for line in lines {
        let _ = writeln!(out, "- {line}");
    }
    out
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_gpu() -> AdapterReport {
        AdapterReport {
            name: "Test GPU".into(),
            vendor_id: 0x10DE,
            dedicated_mb: 6144,
            local_budget_mb: 5233,
            local_in_use_mb: 688,
            non_local_budget_mb: 16_000,
            gpu_upload_heap: Tri::Unknown,
            tiled_resources_tier: 3,
            uma: false,
            mesh_shaders: true,
            highest_shader_model: "6.8".into(),
        }
    }

    #[test]
    fn render_lists_every_field() {
        let text = render(&[test_gpu()]);
        for expected in [
            "Test GPU",
            "5233",
            "GPU upload heap: unknown (runtime does not report it)",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
    }

    #[test]
    fn render_writes_one_line_per_field() {
        let expected = "\
# GPU adapters

## Test GPU

- Vendor ID: 0x10DE
- Dedicated video memory: 6144 MB
- Local memory: budget 5233 MB, in use by this process 688 MB
- Non-local memory: budget 16000 MB
- Unified memory (UMA): no
- GPU upload heap: unknown (runtime does not report it)
- Tiled resources tier: 3
- Mesh shaders: yes
- Highest shader model: 6.8
";
        assert_eq!(render(&[test_gpu()]), expected);
    }

    #[test]
    fn render_tells_yes_from_no_and_from_unknown() {
        let yes = AdapterReport {
            gpu_upload_heap: Tri::Yes,
            uma: true,
            mesh_shaders: false,
            tiled_resources_tier: 0,
            ..test_gpu()
        };
        let text = render(&[yes]);
        assert!(text.contains("GPU upload heap: yes\n"), "{text}");
        assert!(text.contains("Unified memory (UMA): yes\n"), "{text}");
        assert!(text.contains("Mesh shaders: no\n"), "{text}");
        assert!(
            text.contains("Tiled resources tier: not supported\n"),
            "{text}"
        );
        let no = AdapterReport {
            gpu_upload_heap: Tri::No,
            ..test_gpu()
        };
        assert!(render(&[no]).contains("GPU upload heap: no\n"));
    }

    #[test]
    fn render_gives_every_adapter_its_section_in_order() {
        let second = AdapterReport {
            name: "Second GPU".into(),
            ..test_gpu()
        };
        let text = render(&[test_gpu(), second]);
        let first_at = text.find("## Test GPU").expect("first section");
        let second_at = text.find("## Second GPU").expect("second section");
        assert!(first_at < second_at, "{text}");
    }

    #[test]
    fn render_without_adapters_says_so() {
        assert!(render(&[]).contains("No hardware GPU adapter found."));
    }

    #[test]
    fn shader_models_are_written_as_major_dot_minor() {
        assert_eq!(shader_model_text(D3D_SHADER_MODEL_6_0.0), "6.0");
        assert_eq!(shader_model_text(D3D_SHADER_MODEL_6_6.0), "6.6");
        assert_eq!(shader_model_text(D3D_SHADER_MODEL_5_1.0), "5.1");
    }

    #[test]
    fn the_adapter_name_stops_at_the_first_nul() {
        let mut description = [0_u16; 128];
        for (slot, unit) in description.iter_mut().zip("RTX 3050".encode_utf16()) {
            *slot = unit;
        }
        assert_eq!(adapter_name(&description), "RTX 3050");
        let full: Vec<u16> = "abc".encode_utf16().collect();
        assert_eq!(adapter_name(&full), "abc");
    }

    #[test]
    #[ignore = "needs a GPU"]
    fn probe_finds_a_hardware_adapter() {
        let reports = probe().expect("probe");
        assert!(
            reports.iter().any(|report| report.dedicated_mb > 0),
            "{reports:?}"
        );
    }
}
