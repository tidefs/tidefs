(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import PinSweep.
Local Open Scope string_scope.
(* The only compound operator in the guard language is short-circuit OR. *)
Fixpoint expression g (a b : string) := match g with First => a | Second => b
  | Either l r => expression l a b ++ " || " ++ expression r a b end.
Definition render_external := expression external_guard
  "lookups.contains_key(&n.get())"
  "handles.values().any(|o| matches!(o, Open::File { ino, .. } if *ino == n.get()))".
(* The guest uses its attachment ledger and regular-file handle table. *)
Definition render_guest_external := expression external_guard
  "ledger.count(n.get()) != 0" "held.references(n.get())".
Definition render_sweep := "pins.retain(|n, h| {
    let keep = " ++ expression retention_guard "live.inodes.contains_key(n)" "referenced(*n)" ++ ";
    if !keep {
        pool.handles.pins.remove(&h.serial);
    }
    keep
})".
Set Printing Width 2000.
Redirect "pin-external" Eval vm_compute in render_external.
Redirect "pin-guest-external" Eval vm_compute in render_guest_external.
Redirect "pin-sweep" Eval vm_compute in render_sweep.
