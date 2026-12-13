(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The adapter supplies the exact current binding, not merely a matching
   inode number. The descriptor's terminal state and readback verification
   are separate: neither the status reply nor view withdrawal frees a pin. *)
Inductive custody := Outstanding | Terminal.
Definition may_release c :=
  match c with Outstanding => false | Terminal => true end.
Definition may_reply c (read_view current_view read_binding current_binding : nat)
    (frame receipt chunk : bool) :=
  may_release c && (read_view =? current_view) && (read_binding =? current_binding)
    && frame && receipt && chunk.

Theorem no_reply_or_reuse_during_custody v v' h h' frame receipt chunk :
  may_release Outstanding = false /\
  may_reply Outstanding v v' h h' frame receipt chunk = false.
Proof. reflexivity || now split. Qed.

Theorem replaced_view_refuses_verified_bytes v v' h h' :
  v <> v' -> may_reply Terminal v v' h h' true true true = false.
Proof. intros H. unfold may_reply. now rewrite (proj2 (Nat.eqb_neq _ _) H). Qed.

Theorem replaced_binding_refuses_verified_bytes v h h' :
  h <> h' -> may_reply Terminal v v h h' true true true = false.
Proof. intros H. unfold may_reply. now rewrite Nat.eqb_refl, (proj2 (Nat.eqb_neq _ _) H). Qed.

Print Assumptions no_reply_or_reuse_during_custody.
Print Assumptions replaced_view_refuses_verified_bytes.
Print Assumptions replaced_binding_refuses_verified_bytes.

(* This dispatch is selected only by the private carrier. An unavailable
   view or a busy adapter does not invoke the ordinary owner-taking read. *)
Inductive open_view_reply := VerifiedBytes | Retry | BadHandle | ReadFault.
Definition dispatch_open_view (valid ready available verified : bool) :=
  if valid then
    if ready && available then
      if verified then VerifiedBytes else ReadFault
    else Retry
  else BadHandle.

Theorem unavailable_open_view_retries ready verified :
  dispatch_open_view true ready false verified = Retry.
Proof. now destruct ready. Qed.

Theorem open_view_bytes_require_available_verification valid ready available verified :
  dispatch_open_view valid ready available verified = VerifiedBytes ->
  valid = true /\ ready = true /\ available = true /\ verified = true.
Proof. destruct valid, ready, available, verified; simpl; intros H; try discriminate; auto. Qed.

Print Assumptions unavailable_open_view_retries.
Print Assumptions open_view_bytes_require_available_verification.
