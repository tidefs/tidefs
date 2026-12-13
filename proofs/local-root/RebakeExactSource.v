(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Import ListNotations.

(* One verified chunk supplies bytes for its own slot. A hole (including
   a missing row) has no source bytes to copy. Remapping may change only
   storage identity. The caller must establish the exact signed source and
   receipt, and the encoder must preserve the abstract bytes. *)
Record row := { location : nat; bytes : list nat }.
Definition layout := list (option row).
Fixpoint remap (rows : layout) (index destination : nat) : option layout :=
  match rows, index with
  | Some old :: tail, 0 => Some (Some {| location := destination; bytes := bytes old |} :: tail)
  | _ :: _, 0 => None
  | head :: tail, S i => option_map (cons head) (remap tail i destination)
  | [], _ => None
  end.

Definition logical (rows : layout) := map (option_map bytes) rows.

Theorem remap_preserves_data_and_holes rows index destination next :
  remap rows index destination = Some next -> logical rows = logical next.
Proof.
  revert index next. induction rows as [|[head|] tail IH]; intros [|i] next H;
    simpl in H; try discriminate; try (inversion H; reflexivity);
    destruct (remap tail i destination) as [changed|] eqn:E; simpl in H; try discriminate;
    inversion H; subst; simpl; f_equal; eapply IH; exact E.
Qed.

Theorem missing_or_hole_cannot_be_remapped rows index destination :
  nth_error rows index = None \/ nth_error rows index = Some None ->
  remap rows index destination = None.
Proof.
  revert index. induction rows as [|[head|] tail IH]; intros [|i] H; simpl in *;
    try reflexivity; try (destruct H; discriminate);
    now rewrite (IH i H).
Qed.

Print Assumptions remap_preserves_data_and_holes.
Print Assumptions missing_or_hole_cannot_be_remapped.

(* The worker does not spend append credit. The owner's check covers the
   exact attempt and every observed birth, under one borrow through seal. *)
Definition seal_copy (current same_births : bool) rows index destination :=
  if andb current same_births then remap rows index destination else None.

Theorem displaced_copy_cannot_stage rows index dest current same_births :
  current = false \/ same_births = false ->
  seal_copy current same_births rows index dest = None.
Proof. destruct current, same_births; simpl; intuition discriminate. Qed.

Theorem sealed_copy_preserves_data_and_holes rows index dest current same_births next :
  seal_copy current same_births rows index dest = Some next ->
  current = true /\ same_births = true /\ logical rows = logical next.
Proof.
  destruct current, same_births; simpl; try discriminate.
  intro H. repeat split. eapply remap_preserves_data_and_holes; exact H.
Qed.

Print Assumptions displaced_copy_cannot_stage.
Print Assumptions sealed_copy_preserves_data_and_holes.

(* The dependent layout names the generation supplied by Pool placement.
   Neither an encoded layout nor an issued batch admits root selection. A
   failed barrier or readback does not authorize an exact-key retry. *)
Inductive batch_status := Planned | Issued | Verified | NeedsRecovery.
Definition complete_batch status barrier readback :=
  match status with
  | Issued => if andb barrier readback then Verified else NeedsRecovery
  | other => other
  end.
Definition staged_leaf (status : batch_status) (generation : nat) :=
  match status with Verified => Some generation | _ => None end.

Theorem layout_receipt_available_only_after_full_seal generation barrier readback observed :
  staged_leaf (complete_batch Issued barrier readback) generation = Some observed ->
  barrier = true /\ readback = true /\ observed = generation.
Proof. destruct barrier, readback; simpl; intuition congruence. Qed.

Theorem uncertain_batch_cannot_certify_existing_receipts generation barrier readback :
  staged_leaf (complete_batch (complete_batch Issued false false) barrier readback) generation = None.
Proof. reflexivity. Qed.

Print Assumptions layout_receipt_available_only_after_full_seal.
Print Assumptions uncertain_batch_cannot_certify_existing_receipts.

(* The ordered predecessor rows are split at the authenticated file span.
   Once the span matches, the encoder replaces only that span. The other
   replacements (superblock and snapshot keys) are separately derived from
   the same authenticated envelope. This does not model the Rust decoder. *)
Definition replace_span (current matches : bool) (prefix delta suffix : list nat) :=
  if andb current matches then Some (prefix ++ delta ++ suffix) else None.

Theorem authenticated_delta_preserves_other_rows current matches prefix delta suffix next :
  replace_span current matches prefix delta suffix = Some next ->
  current = true /\ matches = true /\ next = prefix ++ delta ++ suffix.
Proof.
  destruct current, matches; cbn [replace_span andb]; try discriminate.
  intros [= <-]. now repeat split.
Qed.

Print Assumptions authenticated_delta_preserves_other_rows.

(* An inode ID is a nomination, not the physical address of its object.
   This models the rows after the signed envelope and inode bodies have
   been checked. The selected row must match uniquely. *)
Definition nominate_inode (id : nat) (signed_rows : list (nat * nat)) :=
  match filter (fun row => Nat.eqb (fst row) id) signed_rows with
  | [row] => Some (snd row)
  | _ => None
  end.

Theorem nomination_requires_one_signed_row id rows key :
  nominate_inode id rows = Some key ->
  filter (fun row => Nat.eqb (fst row) id) rows = [(id, key)].
Proof.
  unfold nominate_inode.
  destruct (filter _ rows) as [|[found addr] rest] eqn:Rows; try discriminate.
  destruct rest; try discriminate. intros [= <-].
  assert (Member : In (found, addr) (filter (fun row => Nat.eqb (fst row) id) rows))
    by (rewrite Rows; now left).
  apply filter_In in Member. destruct Member as [_ Match]. simpl in Match.
  now apply Nat.eqb_eq in Match; subst.
Qed.

Print Assumptions nomination_requires_one_signed_row.

(* On this carrier recovery obtains its visible prefix from the raw head.
   A retained entry by itself is not a replay head. A present head is
   outside this admission subset even when its prefix is covered. *)
Definition raw_replay_prefix (head : option nat) (entries : list nat) :=
  firstn (match head with Some end_id => end_id | None => 0 end) entries.

Definition admit_exported_rebake (head : option nat) :=
  match head with None => true | Some _ => false end.

Theorem exported_rebake_admits_no_raw_replay head entries :
  admit_exported_rebake head = true -> raw_replay_prefix head entries = [].
Proof. now destruct head. Qed.

Theorem present_head_refuses_even_if_empty : admit_exported_rebake (Some 0) = false.
Proof. reflexivity. Qed.

Print Assumptions exported_rebake_admits_no_raw_replay.
Print Assumptions present_head_refuses_even_if_empty.

(* Source copy and the predecessor graph spend one balance. The graph
   must verify before the first durable reservation; validation cannot
   discard the source debit and start from the original balance. *)
Definition admit_checked_predecessor budget copy_cost graph_cost graph_valid :=
  graph_valid && (copy_cost <=? budget) && (graph_cost <=? budget - copy_cost).

Theorem admitted_predecessor_spends_one_grant budget copy_cost graph_cost valid :
  admit_checked_predecessor budget copy_cost graph_cost valid = true ->
  valid = true /\ copy_cost + graph_cost <= budget.
Proof.
  unfold admit_checked_predecessor. rewrite !andb_true_iff, !Nat.leb_le.
  intros [[Valid Copy] Graph]. split; [exact Valid | lia].
Qed.

Print Assumptions admitted_predecessor_spends_one_grant.

(* The derivative index may be absent at an ordinary root-publication
   cut. The selected graph and side index must be checked independently. *)
Definition admits_without_orphan_recovery index_present (links : list nat) :=
  negb index_present && forallb (fun n => negb (n =? 0)) links.

Theorem exported_rebake_refuses_either_orphan_source index_present links :
  admits_without_orphan_recovery index_present links = true ->
  index_present = false /\ ~ In 0 links.
Proof.
  unfold admits_without_orphan_recovery. rewrite andb_true_iff, negb_true_iff.
  intros [Index Rows]. split; [exact Index |].
  intro Zero. rewrite forallb_forall in Rows. specialize (Rows 0 Zero).
  discriminate.
Qed.

Print Assumptions exported_rebake_refuses_either_orphan_source.

(* Selected reclaim pages are an independent recovery input. Fund their
   complete check before any page body is issued. Issue the marker only
   if that check succeeds; it may still refuse for its own credit. *)
Definition exported_queue_may_reserve budget index_cost page_cost verified marker_funded :=
  admit_checked_predecessor budget index_cost page_cost verified && marker_funded.

Theorem exported_marker_requires_checked_reclaim budget index_cost page_cost verified funded :
  exported_queue_may_reserve budget index_cost page_cost verified funded = true ->
  verified = true /\ index_cost + page_cost <= budget /\ funded = true.
Proof.
  unfold exported_queue_may_reserve. rewrite andb_true_iff.
  intros [Check Funded].
  apply admitted_predecessor_spends_one_grant in Check. intuition.
Qed.

Print Assumptions exported_marker_requires_checked_reclaim.
