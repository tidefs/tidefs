(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Lia Strings.String.
Import ListNotations.
(* A GET is evidence about this observation, never a lifetime or flush receipt.
   PUT acknowledgement is deliberately not a member of this predicate. *)
Inductive check := Transport | FullObject | SameBytes.
Definition required := [Transport; FullObject; SameBytes].
Definition verified (holds:check->bool) := forallb holds required.
Theorem complete_readback holds : verified holds=true <-> forall c,holds c=true.
Proof. unfold verified;rewrite forallb_forall;split;intros H c;[ apply H;destruct c;simpl;auto | intros Hin;apply H ]. Qed.
Definition credit holds prior bytes := if verified holds then prior+bytes else prior.
Theorem mismatch_no_credit holds prior bytes : holds SameBytes=false -> credit holds prior bytes=prior.
Proof. intros H;unfold credit;destruct (verified holds) eqn:E;auto. apply complete_readback with (c:=SameBytes) in E;congruence. Qed.
Local Open Scope string_scope.
Definition rustcheck c := match c with Transport=>"ok"|FullObject=>"code == 200"|SameBytes=>"got == expected" end.
Definition guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "mirror_get_guard" Eval vm_compute in guard.
