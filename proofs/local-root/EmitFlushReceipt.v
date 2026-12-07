(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Strings.String Numbers.DecimalString ZArith.
Require Import FlushReceipt.
Import ListNotations.
Local Open Scope string_scope.
Definition canonical := with_writer (fun access k=>k (access++"?")) "self.writer()" (fun w=>
 project_with (fun f r=>r++".map(|s| Some("++f "s"++"))")
 (fun s=>s++".generation.get()") (w++".flush().map_err(data_error)")).
Set Printing Width 1000.
Redirect "canonical-flush" Eval vm_compute in canonical.
