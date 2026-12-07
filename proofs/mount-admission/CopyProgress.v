(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.
(* A single sequential copy. Staging a read does not acknowledge a write.
   A successful batch accepts all its staged bytes. An error supplies no
   acknowledgement for that batch. This is not a crash-durability model. *)
Record progress := P { accepted : nat; pending : nat }.
Inductive event := Stage (bytes:nat) | AcceptBatch.
Definition step s e := match e with
  | Stage n => P (accepted s) (pending s + n)
  | AcceptBatch => P (accepted s + pending s) 0 end.
Definition failure s : option nat := match accepted s with
  | 0 => None | S n => Some (S n) end.
Lemma count_only_writes s n : failure (step s (Stage n)) = failure s.
Proof. reflexivity. Qed.
Lemma error_exact s : failure s = None <-> accepted s = 0.
Proof. unfold failure; destruct (accepted s); intuition congruence. Qed.
Lemma short_exact s n : failure s = Some n <-> accepted s = n /\ 0 < n.
Proof.
  unfold failure; destruct (accepted s) as [|k]; split.
  - discriminate.
  - intros [? ?]; lia.
  - intro H; inversion H; lia.
  - intros [H _]; now rewrite H.
Qed.
Lemma transferred s : accepted (step s AcceptBatch) = accepted s + pending s.
Proof. reflexivity. Qed.
Lemma resume_exact base s n : failure s = Some n -> base + n = base + accepted s.
Proof. intro H; apply short_exact in H; lia. Qed.
Example refused_second_batch : failure (fold_left step [Stage 4;AcceptBatch;Stage 3] (P 0 0)) = Some 4.
Proof. reflexivity. Qed.
