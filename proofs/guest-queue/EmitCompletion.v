(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
From TideGuest Require Import Completion.
Open Scope string_scope.
Set Printing Width 1000.
Redirect "completion" Eval vm_compute in program.
Redirect "guard" Eval vm_compute in rust_guard.
