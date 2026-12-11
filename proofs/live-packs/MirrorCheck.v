(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool Lia Strings.String.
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
(* The worker issues a mirror receipt only after the current view has
   a complete local plan. It advances a monotone cursor after settling each
   exact receipt. A stale completion cannot advance a successor plan. *)
Definition next_mirror current sealed rows cursor :=
  current && (sealed =? rows) && (cursor <? rows).
Definition settle_mirror current exact cursor frames :=
  if current && exact then cursor + frames else cursor.

Theorem no_upload_for_incomplete_plan current sealed rows cursor :
  sealed <> rows -> next_mirror current sealed rows cursor = false.
Proof.
  intro H. apply Nat.eqb_neq in H. unfold next_mirror.
  now rewrite H, andb_false_r, andb_false_l.
Qed.

Theorem settling_exact_mirror_advances cursor frames :
  0 < frames -> cursor < settle_mirror true true cursor frames.
Proof. unfold settle_mirror. simpl. lia. Qed.

Theorem stale_completion_leaves_successor_cursor exact cursor frames :
  settle_mirror false exact cursor frames = cursor.
Proof. reflexivity. Qed.
Print Assumptions no_upload_for_incomplete_plan.
Print Assumptions settling_exact_mirror_advances.
Print Assumptions stale_completion_leaves_successor_cursor.

(* The caller verifies a private bounded buffer. The upload consumes that
   same buffer; trust the pipe and curl's ordinary stdin contract, not a
   second device read. A new read of the inode is not an input here. *)
Definition upload_octets (checked : option (list nat)) : option (list nat) := checked.
Theorem upload_uses_verified_octets checked sent :
  upload_octets checked = Some sent -> checked = Some sent.
Proof. exact (fun H => H). Qed.
Print Assumptions upload_uses_verified_octets.

Local Open Scope string_scope.
Definition rustcheck c := match c with Transport=>"ok"|FullObject=>"code == 200"|SameBytes=>"got == expected" end.
Definition guard := concat " && " (map rustcheck required).
Set Printing Width 1000000.
Redirect "mirror_get_guard" Eval vm_compute in guard.
