(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import PinRefresh.
Local Open Scope string_scope.
Definition install_when equal unequal := match equal, unequal with
  | InstallData, KeepData => "if pin.file.root == old_root { pin.file = fresh.clone(); }"
  | KeepData, InstallData => "if pin.file.root != old_root { pin.file = fresh.clone(); }"
  | InstallData, InstallData => "pin.file = fresh.clone();"
  | KeepData, KeepData => "()" end.
(* Result::inspect is the Returned/Failed branch. values_mut visits the
   placement without touching the map's key (the handle serial). *)
Definition render_refresh := "publication.inspect(|_| {
    for pin in self.pins.values_mut().filter(|pin| pin.seal.is_none()) {
        " ++ install_when (select_edit true) (select_edit false) ++ "
    }
})".
Set Printing Width 2000.
Redirect "pin-refresh" Eval vm_compute in render_refresh.
