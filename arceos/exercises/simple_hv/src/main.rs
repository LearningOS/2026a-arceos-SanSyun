#![cfg_attr(feature = "axstd", no_std)]
#![cfg_attr(feature = "axstd", no_main)]
#![feature(asm_const)]
#![feature(riscv_ext_intrinsics)]

#[cfg(feature = "axstd")]
extern crate axstd as std;
extern crate alloc;
#[macro_use]
extern crate axlog;

mod task;
mod vcpu;
mod regs;
mod csrs;
mod sbi;
mod loader;

use vcpu::VmCpuRegisters;
use riscv::register::{scause, sstatus, stval};
use csrs::defs::hstatus;
use tock_registers::LocalRegisterCopy;
use csrs::{RiscvCsrTrait, CSR};
use vcpu::_run_guest;
use sbi::SbiMessage;
use loader::load_vm_image;
use axhal::mem::PhysAddr;
use crate::regs::GprIndex::{self, A0, A1};

const VM_ENTRY: usize = 0x8020_0000;

#[cfg_attr(feature = "axstd", no_mangle)]
fn main() {
    ax_println!("Hypervisor ...");

    // A new address space for vm.
    let mut uspace = axmm::new_user_aspace().unwrap();

    // Load vm binary file into address space.
    if let Err(e) = load_vm_image("/sbin/skernel2", &mut uspace) {
        panic!("Cannot load app! {:?}", e);
    }

    // Setup context to prepare to enter guest mode.
    let mut ctx = VmCpuRegisters::default();
    prepare_guest_context(&mut ctx);

    // Setup pagetable for 2nd address mapping.
    let ept_root = uspace.page_table_root();
    prepare_vm_pgtable(ept_root);

    // Kick off vm and wait for it to exit.
    while !run_guest(&mut ctx) {
    }

    ax_println!("Hypervisor ok!");
}

fn prepare_vm_pgtable(ept_root: PhysAddr) {
    let hgatp = 8usize << 60 | usize::from(ept_root) >> 12;
    unsafe {
        core::arch::asm!(
            "csrw hgatp, {hgatp}",
            hgatp = in(reg) hgatp,
        );
        core::arch::riscv64::hfence_gvma_all();
    }
}

fn run_guest(ctx: &mut VmCpuRegisters) -> bool {
    unsafe {
        _run_guest(ctx);
    }

    vmexit_handler(ctx)
}

#[allow(unreachable_code)]
fn vmexit_handler(ctx: &mut VmCpuRegisters) -> bool {
    use scause::{Exception, Trap};

    let scause = scause::read();
    match scause.cause() {
        Trap::Exception(Exception::VirtualSupervisorEnvCall) => {
            let sbi_msg = SbiMessage::from_regs(ctx.guest_regs.gprs.a_regs()).ok();
            ax_println!("VmExit Reason: VSuperEcall: {:?}", sbi_msg);

            // A legacy SBI shutdown call or an SRST reset request ends the VM.
            if let Some(SbiMessage::Reset(_)) = sbi_msg {
                let a0 = ctx.guest_regs.gprs.reg(A0);
                let a1 = ctx.guest_regs.gprs.reg(A1);
                ax_println!("a0 = {:#x}, a1 = {:#x}", a0, a1);
                assert_eq!(a0, 0x6688);
                assert_eq!(a1, 0x1234);
                ax_println!("Shutdown vm normally!");
                return true;
            }
            panic!("bad sbi message! {:?}", sbi_msg);
        },
        Trap::Exception(Exception::IllegalInstruction) => {
            // VS-mode cannot access machine-mode CSRs. Emulate a read of
            // `mhartid` (`csrr rd, mhartid`) and skip the instruction.
            let inst = stval::read();
            let is_csr_read = inst & 0x7f == 0x73 && (inst >> 12) & 0x7 == 0b010;
            let csr = (inst >> 20) & 0xfff;
            if is_csr_read && csr == 0xf14 {
                let rd = GprIndex::from_raw(((inst >> 7) & 0x1f) as u32);
                if let Some(gpr) = rd {
                    ctx.guest_regs.gprs.set_reg(gpr, 0x1234);
                    ctx.guest_regs.sepc += 4;
                    return false;
                }
            }
            panic!(
                "Bad instruction: {:#x} sepc: {:#x}",
                inst,
                ctx.guest_regs.sepc
            );
        },
        Trap::Exception(Exception::LoadGuestPageFault) => {
            // The guest loads its boot argument from guest physical address
            // 0x40. That address is not backed by a stage-2 page, so emulate
            // the 8-byte load and skip the instruction.
            let fault_addr = stval::read();
            if fault_addr == 0x40 {
                ctx.guest_regs.gprs.set_reg(A0, 0x6688);
                ctx.guest_regs.sepc += 4;
                return false;
            }
            panic!(
                "LoadGuestPageFault: stval{:#x} sepc: {:#x}",
                fault_addr,
                ctx.guest_regs.sepc
            );
        },
        _ => {
            panic!(
                "Unhandled trap: {:?}, sepc: {:#x}, stval: {:#x}",
                scause.cause(),
                ctx.guest_regs.sepc,
                stval::read()
            );
        }
    }
    false
}

fn prepare_guest_context(ctx: &mut VmCpuRegisters) {
    // Set hstatus
    let mut hstatus = LocalRegisterCopy::<usize, hstatus::Register>::new(
        riscv::register::hstatus::read().bits(),
    );
    // Set Guest bit in order to return to guest mode.
    hstatus.modify(hstatus::spv::Guest);
    // Set SPVP bit in order to accessing VS-mode memory from HS-mode.
    hstatus.modify(hstatus::spvp::Supervisor);
    CSR.hstatus.write_value(hstatus.get());
    ctx.guest_regs.hstatus = hstatus.get();

    // Set sstatus in guest mode.
    let mut sstatus = sstatus::read();
    sstatus.set_spp(sstatus::SPP::Supervisor);
    ctx.guest_regs.sstatus = sstatus.bits();
    // Return to entry to start vm.
    ctx.guest_regs.sepc = VM_ENTRY;
}
