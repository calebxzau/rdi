//! Run with Windows Cargo. Only fresh fixtures under %TEMP% are submitted to Shell.
use std::{
    cell::{Cell, RefCell},
    fs,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::{implement, ComObject, Ref, Result, HRESULT, HSTRING, PCWSTR},
    Win32::{Foundation::E_ABORT, System::Com::*, UI::Shell::*},
};

#[implement(IFileOperationProgressSink)]
struct Probe {
    start: Instant,
    samples: RefCell<Vec<(u128, u32, u32)>>,
    recycled: Cell<bool>,
    flags: Cell<u32>,
    result: Cell<Option<HRESULT>>,
}

impl IFileOperationProgressSink_Impl for Probe_Impl {
    fn UpdateProgress(&self, total: u32, done: u32) -> Result<()> {
        self.samples
            .borrow_mut()
            .push((self.start.elapsed().as_micros(), total, done));
        Ok(())
    }
    fn PreDeleteItem(&self, flags: u32, _: Ref<'_, IShellItem>) -> Result<()> {
        self.flags.set(flags);
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            return Err(E_ABORT.into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        hr: HRESULT,
        new: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.result.set(Some(hr));
        self.recycled.set(!new.is_null());
        Ok(())
    }
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<'_, IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<'_, IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        _: HRESULT,
        _: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

type RunResult = std::result::Result<(), Box<dyn std::error::Error>>;

fn run(count: usize) -> RunResult {
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = std::env::temp_dir().join(format!("rdi-recycle-{count}-{nonce}"));
    fs::create_dir(&path)?;
    eprintln!("Creating {}", path.display());
    for i in 0..count {
        let sub = path.join((i / 100).to_string());
        if i % 100 == 0 {
            fs::create_dir(&sub)?;
        }
        fs::File::create_new(sub.join(format!("{i}.dat")))?;
    }
    // The calling thread owns the STA until all Shell interfaces are dropped.
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(
            FOF_NO_UI | FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOFX_RECYCLEONDELETE,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        op.DeleteItem(&item, None)?;
        let probe = ComObject::new(Probe {
            start: Instant::now(),
            samples: RefCell::default(),
            recycled: Cell::new(false),
            flags: Cell::new(0),
            result: Cell::new(None),
        });
        let sink: IFileOperationProgressSink = probe.to_interface();
        let cookie = op.Advise(&sink)?;
        let performed = op.PerformOperations();
        let elapsed = probe.start.elapsed().as_micros();
        let aborted = op.GetAnyOperationsAborted();
        let detached = op.Unadvise(cookie);
        let samples = probe.samples.borrow();
        for (us, total, done) in samples.iter() {
            println!("{count},{us},{total},{done}");
        }
        let middle = samples
            .iter()
            .filter(|&&(_, total, done)| done > 0 && done < total)
            .count();
        eprintln!("files={count} elapsed_us={elapsed} callbacks={} intermediate={middle} flags={:#x} result={:?} recycled={} aborted={aborted:?}",samples.len(),probe.flags.get(),probe.result.get(),probe.recycled.get());
        performed?;
        detached?;
        if aborted?.as_bool() {
            return Err("Shell aborted operation".into());
        }
        probe.result.get().ok_or("Missing PostDeleteItem")?.ok()?;
        if !probe.recycled.get() || path.try_exists()? {
            return Err("Recycle not confirmed".into());
        }
    }
    Ok(())
}

fn main() -> RunResult {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    println!("files,elapsed_us,total,done");
    let result = [100, 10_000, 50_000].into_iter().try_for_each(run);
    unsafe {
        CoUninitialize();
    }
    result
}
