(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The numbers stand for exact authenticated bindings and complete record
   identities, not checksums called on untrusted bytes by this model. *)
Inductive Copy := Empty (binding : nat) | Body (binding record : nat) | Invalid.
Inductive Seen := Virgin | Exact (record : nat) | Damaged | Foreign.
Inductive Decision := End | Stage (record : nat) | Refuse.

Definition inspect expected copy :=
  match copy with
  | Empty binding => if binding =? expected then Virgin else Foreign
  | Body binding record => if binding =? expected then Exact record else Foreign
  | Invalid => Damaged
  end.

Definition decide (required : bool) a b :=
  match a, b with
  | Virgin, Virgin => if required then Refuse else End
  | Exact x, Exact y => if x =? y then Stage x else Refuse
  | Exact x, (Virgin | Damaged) | (Virgin | Damaged), Exact x => Stage x
  | _, _ => Refuse
  end.

Theorem end_requires_two_exact_empty expected required a b :
  decide required (inspect expected a) (inspect expected b) = End <->
  required = false /\ a = Empty expected /\ b = Empty expected.
Proof.
  destruct required, a, b; simpl;
    repeat match goal with
           | |- context [Nat.eqb ?a ?b] => destruct (Nat.eqb_spec a b); simpl
           end; intuition congruence.
Qed.

Theorem stale_body_cannot_stage expected actual record other required :
  actual <> expected ->
  decide required (inspect expected (Body actual record)) (inspect expected other) = Refuse.
Proof.
  intros H. simpl. apply Nat.eqb_neq in H. rewrite H. now destruct (inspect expected other).
Qed.

(* An exact acknowledged copy may be preserved or erased. In this fault
   model erasure cannot reconstruct a previously authenticated Empty.
   Returning Invalid rather than Empty on failed verification matters. *)
Definition survived binding record (erased : bool) :=
  if erased then Invalid else Body binding record.

Theorem acknowledged_pair_never_ends binding record left_lost right_lost required :
  decide required (inspect binding (survived binding record left_lost))
                  (inspect binding (survived binding record right_lost)) =
  if left_lost && right_lost then Refuse else Stage record.
Proof.
  destruct left_lost, right_lost; unfold survived, inspect, decide;
    rewrite ?Nat.eqb_refl; reflexivity.
Qed.

(* Rollback can restore two exact sentinels. An observer that sees only
   the two images cannot tell that history from an unused position. *)
Definition observed_after_rollback binding (_acknowledged : bool) :=
  (Empty binding, Empty binding).

Theorem no_local_rule_serves_virgin_and_detects_exact_rollback
    (recover : Copy * Copy -> Decision) binding :
  recover (observed_after_rollback binding false) = End ->
  recover (observed_after_rollback binding true) <> Refuse.
Proof. unfold observed_after_rollback. congruence. Qed.

(* Two physical positions are derived from the selected root. A second
   complete image is not authority to jump over a missing first one. *)
Definition replay_two first second : option (list nat) :=
  match first, second with
  | End, End => Some []
  | Stage one, End => Some [one]
  | Stage one, Stage two => Some [one; two]
  | _, _ => None
  end.

Theorem second_record_cannot_jump_gap tail : replay_two End (Stage tail) = None.
Proof. reflexivity. Qed.

Theorem except_on_refusal_acknowledged_two_stay_ordered
    b0 b1 first second l0 r0 l1 r1 required :
  replay_two (decide required (inspect b0 (survived b0 first l0))
                              (inspect b0 (survived b0 first r0)))
             (decide required (inspect b1 (survived b1 second l1))
                              (inspect b1 (survived b1 second r1))) =
  if (l0 && r0) || (l1 && r1) then None else Some [first; second].
Proof.
  rewrite !acknowledged_pair_never_ends. now destruct l0, r0, l1, r1.
Qed.

(* Folding and opening the next window are separate decisions. Stable
   coverage is not permission to reuse ranges held by the old submitter. *)
Definition rearm collected covered repairs_drained providers_drained :=
  collected && covered && repairs_drained && providers_drained.

Theorem rearm_requires_coverage_and_no_old_providers c s r p :
  rearm c s r p = true -> c = true /\ s = true /\ r = true /\ p = true.
Proof. unfold rearm. now rewrite !andb_true_iff; tauto. Qed.

Print Assumptions end_requires_two_exact_empty.
Print Assumptions stale_body_cannot_stage.
Print Assumptions acknowledged_pair_never_ends.
Print Assumptions no_local_rule_serves_virgin_and_detects_exact_rollback.
Print Assumptions second_record_cannot_jump_gap.
Print Assumptions except_on_refusal_acknowledged_two_stay_ordered.
Print Assumptions rearm_requires_coverage_and_no_old_providers.

(* Each intent issues one wait; draining a nonempty window spends the
   unchanged two-barrier fold. Arming within the fold adds no wait here. *)
Definition baseline_waits writes := 2 * writes.
Definition complete_window_waits writes := writes + 2.

Theorem no_amortized_barrier_saving_through_two writes :
  0 < writes <= 2 -> baseline_waits writes <= complete_window_waits writes.
Proof. unfold baseline_waits, complete_window_waits. lia. Qed.

Print Assumptions no_amortized_barrier_saving_through_two.

(* Staging and witness sync do not move the decision. A selected fold
   reads the verified canonical image, not the retained source window. *)
Section FoldAuthority.
Context {State Write : Type} (apply_write : State -> Write -> State).

Definition recover_fold (selected : bool) (base : State) (prefix : list Write)
    (canonical : option State) :=
  if selected then canonical else Some (fold_left apply_write prefix base).

Theorem same_view_across_exact_fold base prefix canonical :
  canonical = fold_left apply_write prefix base ->
  recover_fold false base prefix (Some canonical) =
  recover_fold true base prefix (Some canonical).
Proof. simpl. now intros ->. Qed.

Theorem selected_fold_ignores_old_source base stale1 stale2 canonical :
  recover_fold true base stale1 canonical = recover_fold true base stale2 canonical.
Proof. reflexivity. Qed.

Theorem damaged_selected_fold_refuses base prefix :
  recover_fold true base prefix None = None.
Proof. reflexivity. Qed.
End FoldAuthority.

Definition fold_retry_receipt converged fresh_sync exact_closure :=
  converged && fresh_sync && exact_closure.

Theorem converged_copies_alone_do_not_authorize_receipt exact :
  fold_retry_receipt true false exact = false.
Proof. reflexivity. Qed.

Print Assumptions same_view_across_exact_fold.
Print Assumptions selected_fold_ignores_old_source.
Print Assumptions damaged_selected_fold_refuses.
Print Assumptions converged_copies_alone_do_not_authorize_receipt.
