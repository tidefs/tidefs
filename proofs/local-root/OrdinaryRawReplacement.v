(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import ReceiptedCheckpoint.
Import ListNotations.

(* The caller has verified the current receipt and its target independently.
   Births are chronological on one append-only member. EOF, explicit absence
   and media errors are not evidence of a later append. The filter excludes
   retired records and records not strictly older than the current receipt. *)
Definition rescue (receipt indexed : nat) (record : nat * bool) : bool :=
  (receipt <? indexed) && (fst record <? receipt) && negb (snd record).

Theorem rescue_requires_shadow_and_eligible_predecessor receipt indexed birth retired :
  rescue receipt indexed (birth, retired) = true <-> birth < receipt /\ receipt < indexed /\ retired = false.
Proof.
  unfold rescue; simpl fst. rewrite !andb_true_iff, !Nat.ltb_lt, negb_true_iff. tauto.
Qed.

Corollary damaged_current_birth_does_not_authorize_search receipt indexed birth retired :
  indexed <= receipt -> rescue receipt indexed (birth, retired) = false.
Proof.
  intros H. destruct (rescue receipt indexed (birth, retired)) eqn:R; [|reflexivity].
  apply rescue_requires_shadow_and_eligible_predecessor in R. lia.
Qed.

(* [prior] represents the filtered, verified records. Searching them may
   recover the bytes named by the receipt, never the unreceipted shadow.
   Digest equivalence, complete replay and persistence barriers are assumed. *)
Theorem ordinary_replacement_cut_preserves_named_bytes
    {Payload : Type} (matches : Payload -> Payload -> bool)
    (exact : forall named stored, matches named stored = true <-> stored = named)
    named shadow prior :
  In named prior -> read_checkpoint matches named (Readable shadow) prior = Some named.
Proof. apply replacement_payload_without_receipt. exact exact. Qed.

Print Assumptions rescue_requires_shadow_and_eligible_predecessor.
Print Assumptions damaged_current_birth_does_not_authorize_search.
Print Assumptions ordinary_replacement_cut_preserves_named_bytes.
