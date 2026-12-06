(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.
(* Pure construction of Linux parameters returns either its refusal or a grant.
   No assumption that a constructed parameter record will be accepted by Linux. *)
Inductive backing := Create | Reopen | ClaimDevice.
Inductive step := Validate | OpenBacking.
Definition program := [Validate;OpenBacking].
Section Execution.
 Context {error:Type}.
 Inductive result := Checked | Rejected (why:error).
 Record trace := Trace { refusal:option error; attempted:list backing }.
 Fixpoint run (op:backing) (check:result) (steps:list step) := match steps with
 | [] => Trace None []
 | Validate::tl => match check with Rejected why=>Trace (Some why) [] | Checked=>run op check tl end
 | OpenBacking::tl => let rest:=run op check tl in Trace (refusal rest) (op::attempted rest)
 end.
 Theorem reject_no_effect op e : run op (Rejected e) program=Trace (Some e) [].
 Proof. reflexivity. Qed.
 Theorem open_exactly_on_grant op check : attempted (run op check program)=[op] <-> check=Checked.
 Proof. destruct check;cbn;intuition congruence. Qed.
End Execution.
