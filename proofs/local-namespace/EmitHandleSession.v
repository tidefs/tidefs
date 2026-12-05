(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import HandleSession.
Local Open Scope string_scope.
Definition render_instruction i := match i with Reject => "None"
  | Fetch => "self.pins.get(&h.serial)" | Take => "self.pins.remove(&h.serial)" end.
Definition render_handle op := "if self.same_session(h) {
    " ++ render_instruction (route true op) ++ "
} else {
    " ++ render_instruction (route false op) ++ "
}".
Set Printing Width 2000.
Redirect "handle-inspect" Eval vm_compute in render_handle Inspect.
Redirect "handle-close" Eval vm_compute in render_handle Close.
