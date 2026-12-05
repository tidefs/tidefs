(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import HandleSerial.
Local Open Scope string_scope.
Definition render_admission a := match a with NoSlot => "None"
  | CheckedSuccessor => "self.last.checked_add(1)" end.
Definition render_serial := "if self.pins.len() >= Self::LIMIT {
    " ++ render_admission (choose_serial true) ++ "
} else {
    " ++ render_admission (choose_serial false) ++ "
}".
Set Printing Width 2000.
Redirect "handle-serial" Eval vm_compute in render_serial.
