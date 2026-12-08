(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Bool.
Import ListNotations.

Section Recovery.
Context {Payload : Type}.
(* One admitted member and a current, independently verified receipt.
   A match represents both exact length and digest. Locations passed to the
   search are integrity-checked and in decreasing physical sequence order.
   The append-only member must retain the selected predecessor until another
   receipt is durable. Import and a later checkpoint's rollback capture both
   use this selection when the indexed record fails its payload checksum.
   Receipt convergence and media verification are outside this model. *)
Variable matches : Payload -> Payload -> bool.
Hypothesis exact : forall named stored, matches named stored = true <-> stored = named.

Inductive indexed := Missing | Unreadable | Readable (payload : Payload).

Definition read_checkpoint (named : Payload) (current : indexed)
    (prior : list Payload) : option Payload :=
  match current with
  | Missing => None
  | Unreadable => find (matches named) prior
  | Readable latest => if matches named latest then Some latest else find (matches named) prior
  end.

Theorem only_receipted_bytes named current prior result :
  read_checkpoint named current prior = Some result -> result = named.
Proof.
  destruct current as [| |latest]; cbn; try discriminate.
  - intro R. apply find_some in R as [_ M]. now apply exact.
  - destruct (matches named latest) eqn:M.
    + intros [= <-]. now apply exact.
    + intro R. apply find_some in R as [_ M']. now apply exact.
Qed.

Theorem replacement_payload_without_receipt named latest prior :
  In named prior -> read_checkpoint named (Readable latest) prior = Some named.
Proof.
  intros Retained. destruct (read_checkpoint named (Readable latest) prior) eqn:R.
  - now apply only_receipted_bytes in R as ->.
  - simpl in R. destruct (matches named latest); try discriminate.
    apply (find_none _ _ R) in Retained.
    assert (matches named named = true) by (apply exact; reflexivity).
    congruence.
Qed.

Theorem unreadable_replacement_uses_receipted_predecessor named prior :
  In named prior -> read_checkpoint named Unreadable prior = Some named.
Proof.
  intros Retained. simpl. destruct (find (matches named) prior) eqn:R.
  - apply find_some in R as [_ M]. now apply exact in M as ->.
  - apply (find_none _ _ R) in Retained.
    assert (matches named named = true) by (apply exact; reflexivity).
    congruence.
Qed.

Theorem replacement_receipt_selects_successor predecessor successor :
  read_checkpoint successor (Readable successor) [predecessor] = Some successor.
Proof.
  assert (matches successor successor = true) by (apply exact; reflexivity).
  simpl. now rewrite H.
Qed.
(* A two-member publisher can replace either indexed payload before its
   common old receipt changes. A retained old version on each member
   suffices; the new payloads need not agree or occur at the same offset. *)
Theorem mirrored_prepare_keeps_named_checkpoint named a b prior_a prior_b :
  In named prior_a -> In named prior_b ->
  (read_checkpoint named (Readable a) prior_a,
   read_checkpoint named (Readable b) prior_b) = (Some named, Some named).
Proof.
  intros A B. rewrite (replacement_payload_without_receipt named a prior_a A),
    (replacement_payload_without_receipt named b prior_b B). reflexivity.
Qed.
End Recovery.

(* The single-member publisher owns a receipt transition, not a second store
   transaction. PayloadExact means that the append's barrier completed and
   an integrity-checked read returned exactly the requested bytes. The old
   receipt and its exact lifetime remain eligible until a successor receipt
   can be selected. Assume the carrier implements these barriers and record
   verification; no filesystem or device effects are proved here. *)
Inductive checkpoint_step :=
| PayloadPending | PayloadRejected | PayloadExact
| ReceiptUncertain | ReceiptExact | FinalBarrier.

Definition may_append_receipt step :=
  match step with PayloadExact => true | _ => false end.

Definition recovery_candidates step (previous successor : nat) :=
  match step with
  | PayloadPending | PayloadRejected | PayloadExact => [previous]
  | ReceiptUncertain => [previous; successor]
  | ReceiptExact | FinalBarrier => [successor]
  end.

Definition may_acknowledge step :=
  match step with FinalBarrier => true | _ => false end.

Theorem no_receipt_without_exact_payload step :
  may_append_receipt step = true -> step = PayloadExact.
Proof. now destruct step. Qed.

Theorem rejected_payload_preserves_predecessor previous successor :
  recovery_candidates PayloadRejected previous successor = [previous] /\
  may_append_receipt PayloadRejected = false.
Proof. auto. Qed.

Theorem no_acknowledgement_on_uncertain_receipt previous successor :
  recovery_candidates ReceiptUncertain previous successor = [previous; successor] /\
  may_acknowledge ReceiptUncertain = false.
Proof. auto. Qed.

Theorem acknowledgement_requires_final_barrier step previous successor :
  may_acknowledge step = true ->
  step = FinalBarrier /\ recovery_candidates step previous successor = [successor].
Proof. now destruct step. Qed.

(* Reuse the dependency batch's completed barrier only for the same direct
   member, at the same record frontier, with no pending work belonging to
   the wider Pool barrier. Reusing previously published objects does not by
   itself produce such evidence. This witness cannot satisfy the later
   checkpoint payload, receipt or final acknowledgement barriers. *)
Inductive dependency_barrier := NoBatchBarrier | SyncedBatch (frontier : nat).

Definition may_reuse_dependency_barrier (direct_member : bool)
    (pending_pool_work : bool) (current : nat) (batch : dependency_barrier) :=
  match batch with
  | NoBatchBarrier => false
  | SyncedBatch observed => direct_member && negb pending_pool_work && Nat.eqb observed current
  end.

Theorem reuse_requires_exact_batch_frontier direct pending current batch :
  may_reuse_dependency_barrier direct pending current batch = true ->
  direct = true /\ pending = false /\ batch = SyncedBatch current.
Proof.
  destruct batch as [|observed], direct, pending; simpl; try discriminate.
  now intros H%Nat.eqb_eq; subst.
Qed.

Theorem exact_quiet_batch_satisfies_dependency_cut current :
  may_reuse_dependency_barrier true false current (SyncedBatch current) = true.
Proof. simpl. apply Nat.eqb_refl. Qed.

Theorem dependency_barrier_cannot_acknowledge_checkpoint direct pending current batch :
  may_reuse_dependency_barrier direct pending current batch = true ->
  may_acknowledge PayloadPending = false.
Proof. reflexivity. Qed.

(* The successful synchronous append establishes a durable record at the
   exact frontier. The ordinary strict barrier additionally handles pending
   reclaim state, the raw selector and sidecars. Reuse discharges just the
   receipt's media flush when those extra effects are not needed. It neither
   authenticates the receipt nor authorizes consumer acknowledgement. *)
Definition reuse_receipt_record_flush direct synchronous quiet frontier_match :=
  direct && synchronous && quiet && frontier_match.

Theorem reuse_requires_durable_exact_frontier direct synchronous quiet frontier_match :
  reuse_receipt_record_flush direct synchronous quiet frontier_match = true ->
  direct = true /\ synchronous = true /\ quiet = true /\ frontier_match = true.
Proof. now destruct direct, synchronous, quiet, frontier_match. Qed.

Theorem pending_strict_work_requires_barrier direct synchronous frontier_match :
  reuse_receipt_record_flush direct synchronous false frontier_match = false.
Proof. now destruct direct, synchronous. Qed.

Theorem reused_receipt_flush_is_not_acknowledgement direct synchronous quiet frontier_match :
  reuse_receipt_record_flush direct synchronous quiet frontier_match = true ->
  may_acknowledge ReceiptUncertain = false /\ may_acknowledge ReceiptExact = false.
Proof. auto. Qed.

(* The record bytes alone do not attest whether its owning flush returned.
   An incomplete selecting write may leave the same durable damaged body
   as a later media error on a receipt for an acknowledged checkpoint. *)
Inductive damaged_receipt_history := InterruptedAppend | DamagedAfterAck.
Inductive receipt_body_observation := DamagedBody.
Inductive receipt_recovery := RecoverPrevious | RefuseDamagedSelection.

Definition observe_damaged_receipt (_ : damaged_receipt_history) := DamagedBody.
Definition required_damaged_recovery history :=
  match history with
  | InterruptedAppend => RecoverPrevious
  | DamagedAfterAck => RefuseDamagedSelection
  end.

Theorem damaged_body_alone_cannot_choose_safe_recovery
    (recover : receipt_body_observation -> receipt_recovery) :
  ~ (forall history, recover (observe_damaged_receipt history) =
                     required_damaged_recovery history).
Proof.
  intro H.
  pose proof (H InterruptedAppend) as before.
  pose proof (H DamagedAfterAck) as after.
  change (recover DamagedBody = RecoverPrevious) in before.
  change (recover DamagedBody = RefuseDamagedSelection) in after.
  rewrite before in after. discriminate after.
Qed.

(* The filesystem's singleton quota and feature-pointer tables have no
   receipt-generation consumer. They may keep the existing publication
   only when strict receipt lookup and a byte comparison establish the
   exact desired value. The lookup and the prior publication's durability
   are carrier obligations; this model does not attest either. *)
Section TablePublication.
Context {Bytes : Type}.
Variable equal : Bytes -> Bytes -> bool.
Hypothesis equality_exact : forall a b, equal a b = true <-> a = b.

Definition may_reuse_table existing wanted :=
  match existing with
  | Some current => equal current wanted
  | None => false
  end.

Theorem reuse_requires_exact_published_table existing wanted :
  may_reuse_table existing wanted = true -> existing = Some wanted.
Proof.
  destruct existing as [current|]; cbn; try discriminate.
  intros H. now apply equality_exact in H as ->.
Qed.

Theorem missing_or_changed_table_requires_publication existing wanted :
  existing <> Some wanted -> may_reuse_table existing wanted = false.
Proof.
  intros Different. destruct (may_reuse_table existing wanted) eqn:Decision; auto.
  exfalso. apply Different. now apply reuse_requires_exact_published_table.
Qed.
End TablePublication.
