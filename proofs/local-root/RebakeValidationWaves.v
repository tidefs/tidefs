(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat List Lia.
Import ListNotations.

(* One interval for metadata, one for content, and one for control. Counts
   and bytes do not trade. A wave's charge includes issued work whose result
   was unsatisfactory. Decoded memory and physical custody are separate. *)
Inductive dimension :=
| MetadataReads | MetadataBytes | ContentReads | ContentBytes
| ControlReads | ControlBytes.
Definition credit := dimension -> nat.
Definition fits (cost limit : credit) := forall d, cost d <= limit d.
Definition minus (a b : credit) : credit := fun d => a d - b d.

Fixpoint spent (waves : list credit) (d : dimension) : nat :=
  match waves with
  | [] => 0
  | cost :: rest => cost d + spent rest d
  end.

Inductive run : credit -> list credit -> credit -> Prop :=
| NoWave (available : credit) : run available [] available
| SpendWave (available cost left : credit) (rest : list credit) :
    fits cost available -> run (minus available cost) rest left ->
    run available (cost :: rest) left.

Lemma issued_credit_is_conserved available waves left :
  run available waves left -> forall d, spent waves d + left d = available d.
Proof.
  intro Run. induction Run as [available|available cost left rest Fits Run IH].
  - reflexivity.
  - intro d. specialize (IH d). specialize (Fits d).
    unfold minus in IH. cbn. lia.
Qed.

Theorem waves_and_final_read_fit_original_grant
    original reserved waves left final :
  fits reserved original -> run (minus original reserved) waves left ->
  fits final reserved -> forall d,
    spent waves d + final d + left d <= original d.
Proof.
  intros Reserve Run Final d.
  pose proof (issued_credit_is_conserved _ _ _ Run d) as Sum.
  specialize (Reserve d). specialize (Final d). unfold minus in Sum. lia.
Qed.

(* Collected results may free their buffers, but only [left] governs the
   next wave. Filling one class cannot borrow either the final reserve or
   spare credit from any other class. *)
Theorem exhausted_dimension_refuses_next_wave original reserved waves left next rest end_grant d :
  fits reserved original -> run (minus original reserved) waves left ->
  spent waves d + reserved d = original d -> 0 < next d ->
  ~ run left (next :: rest) end_grant.
Proof.
  intros Reserve Run Full Positive Append.
  pose proof (issued_credit_is_conserved _ _ _ Run d) as Sum.
  pose proof (issued_credit_is_conserved _ _ _ Append d) as Next.
  specialize (Reserve d). unfold minus in Sum. cbn in Next. lia.
Qed.

Theorem final_cannot_borrow_unused_worker_credit reserved final d :
  reserved d < final d -> ~ fits final reserved.
Proof. intros TooLarge Fits. specialize (Fits d). lia. Qed.

Print Assumptions waves_and_final_read_fit_original_grant.
Print Assumptions exhausted_dimension_refuses_next_wave.
Print Assumptions final_cannot_borrow_unused_worker_credit.

(* One raw frame uses either one positioned read or a header and tail.
   A failed transfer cannot issue a retry. The full framed size bounds
   the bytes in either arrangement, including on an early failure. *)
Definition frame_reads (whole : bool) := if whole then 1 else 2.
Definition final_reads copy_whole body_whole :=
  2 * frame_reads copy_whole + frame_reads body_whole.

Theorem bracketed_frame_read_limit copy_whole body_whole :
  3 <= final_reads copy_whole body_whole <= 6.
Proof. destruct copy_whole, body_whole; unfold final_reads, frame_reads; lia. Qed.

Print Assumptions bracketed_frame_read_limit.

(* Off-owner validation borrows a worker and a raw read pin, never a
   write frontier. Losing the reply does not end custody. Collection
   returns evidence only for a live request after terminal completion. *)
Inductive validation := Reading (live : bool) | ReadTerminal (live : bool) | Collected.
Definition cancel_read v :=
  match v with Reading _ => Reading false | ReadTerminal _ => ReadTerminal false | Collected => Collected end.
Definition collect_read v :=
  match v with ReadTerminal live => (Collected, live) | _ => (v, false) end.
Definition needs_worker_slot v :=
  match v with Collected => false | _ => true end.

Theorem cancellation_neither_releases_the_worker_nor_returns_evidence live :
  needs_worker_slot (cancel_read (Reading live)) = true /\
  collect_read (cancel_read (Reading live)) = (Reading false, false) /\
  collect_read (cancel_read (ReadTerminal live)) = (Collected, false).
Proof. repeat split; reflexivity. Qed.

Print Assumptions cancellation_neither_releases_the_worker_nor_returns_evidence.

(* The supervisor may observe a terminal result without collecting it.
   Compare the live capture only after collection; a stale result never
   opens either publication ledger. *)
Definition accepts_publication v (current : bool) := andb (snd (collect_read v)) current.

Theorem publication_requires_live_collected_validation v current :
  accepts_publication v current = true -> v = ReadTerminal true /\ current = true.
Proof. destruct v as [live|live|], current; try destruct live; simpl; intuition discriminate. Qed.

Theorem ready_but_uncollected_validation_holds_its_slot live :
  needs_worker_slot (ReadTerminal live) = true.
Proof. reflexivity. Qed.

Print Assumptions publication_requires_live_collected_validation.
Print Assumptions ready_but_uncollected_validation_holds_its_slot.
