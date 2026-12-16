//! Refuse a permanent delete even if the Shell decides the folder cannot be recycled.
use anyhow::ensure;
use std::{cell::Cell, path::Path};
use windows::{
    Win32::{Foundation::E_ABORT, System::Com::*, UI::Shell::*},
    core::{ComObject, HRESULT, HSTRING, PCWSTR, Ref, Result, implement},
};

pub(in crate::update) fn recycle(path: &Path) -> anyhow::Result<()> {
    // All Shell objects live on the calling worker and drop before CoUninitialize.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = recycle_in_sta(path);
        CoUninitialize();
        result
    }
}

fn recycle_in_sta(path: &Path) -> anyhow::Result<()> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        op.SetOperationFlags(
            FOF_NO_UI
                | FOF_ALLOWUNDO
                | FOF_WANTNUKEWARNING
                | FOFX_RECYCLEONDELETE
                | FOFX_EARLYFAILURE,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
        let guard = ComObject::new(RecycleOnly {
            recycled: Cell::new(false),
        });
        let sink: IFileOperationProgressSink = guard.to_interface();
        op.DeleteItem(&item, &sink)?;
        op.PerformOperations()?;
        ensure!(
            !op.GetAnyOperationsAborted()?.as_bool() && guard.recycled.get(),
            "系统未确认移入回收站"
        );
        Ok(())
    }
}

#[implement(IFileOperationProgressSink)]
struct RecycleOnly {
    recycled: Cell<bool>,
}

#[test]
fn shell_must_request_recycling() {
    let guard = ComObject::new(RecycleOnly {
        recycled: Cell::new(false),
    });
    let sink: IFileOperationProgressSink = guard.to_interface();
    unsafe {
        assert_eq!(sink.PreDeleteItem(0, None).unwrap_err().code(), E_ABORT);
        sink.PreDeleteItem(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32, None)
            .unwrap();
    }
}

impl IFileOperationProgressSink_Impl for RecycleOnly_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<'_, IShellItem>) -> Result<()> {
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
        hr.ok()?;
        self.recycled.set(!new.is_null());
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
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
