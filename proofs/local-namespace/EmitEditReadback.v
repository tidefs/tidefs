(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.
Require Import EditReadback EmitEditPreflight.
Local Open Scope string_scope.
Definition arm := @load_with unit string "Ok(Vec::new())"
 (fun _=>"self.member.reader().read_frame(&p).inspect_err(|_| self.member.fenced = true)").
(* There is no fallback arm for a failed read. The job rule demands a check
   even for full replacement writes: it owns whether the loader is invoked. *)
Definition acquire := "{
    let mut load_old = |i| -> Result<Vec<u8>, Error> {
        match prior(i) {
            None => " ++ arm None ++ ",
            Some(p) => " ++ arm (Some tt) ++ ",
        }
    };
    " ++ EmitEditPreflight.render ++ "
}".
Set Printing Width 2000.
Redirect "edit-checked-input" Eval vm_compute in acquire.
