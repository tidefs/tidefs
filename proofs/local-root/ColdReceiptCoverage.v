(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import RawReceiptScanBatches.
Import ListNotations.

(* One cold pass on a fixed, complete roster and selected index. A slot
   denotes a distinct member and exact frame, not just its object key.
   Fix all other inputs, including any saved ceiling or root digest. *)
Section Coverage.
Context {Frame Error : Type}.
Definition image := nat -> Frame + Error.
Inductive reader :=
  | Done (success : bool)
  | Read (slot : nat) (next : Frame + Error -> reader).
Fixpoint run (p : reader) (m : image) : bool := match p with
  | Done b => b
  | Read i k => run (k (m i)) m
  end.
Fixpoint seen (p : reader) (m : image) : list nat := match p with
  | Done _ => []
  | Read i k => i :: seen (k (m i)) m
  end.
Lemma indistinguishable p m n :
  (forall i, In i (seen p m) -> m i = n i) -> run p m = run p n.
Proof.
  induction p as [b|i k IH]; simpl; intro H; [reflexivity|].
  rewrite <- (H i (or_introl eq_refl)). apply IH. intros j J. apply H. now right.
Qed.

(* The contract rejects an error in ANY required slot. Even an adaptive
   reader needs a fresh observation of each on a successful pass if one
   frame can independently fail with all stored summaries unchanged. *)
Theorem success_covers p required m (fault : Error) :
  (forall n, run p n = true -> forall i, In i required -> exists f, n i = inl f) ->
  run p m = true -> incl required (seen p m).
Proof.
  intros S H i I. destruct (in_dec Nat.eq_dec i (seen p m)) as [Y|N]; [exact Y|].
  pose (bad := fun j => if i =? j then inr fault else m j).
  assert (E : run p m = run p bad).
  { apply indistinguishable. intros j J. unfold bad.
    destruct (i =? j) eqn:B; [apply Nat.eqb_eq in B; subst; contradiction|reflexivity]. }
  rewrite E in H. destruct (S bad H i I) as [f F].
  unfold bad in F. rewrite Nat.eqb_refl in F. discriminate.
Qed.
End Coverage.

(* Complete, stable frame outcomes from this pass only. Store can gather
   in physical order and tag by original ordinal. An unavailable outcome
   (including an inconclusive wider read) requires the exact reader. *)
Section Gather.
Context {Frame State Error : Type}.
Variable inspect : nat -> Frame + Error.
Variable accept : State -> Frame -> State + Error.
Variable gathered : list (nat * (Frame + Error)).
Hypothesis faithful : forall i reply, In (i,reply) gathered -> reply = inspect i.
Definition lookup i := find (fun item => fst item =? i) gathered.
Definition answer i := match lookup i with
  | Some (_,reply) => reply
  | None => inspect i
  end.
Lemma exact_answer i : answer i = inspect i.
Proof.
  unfold answer, lookup. destruct (find _ _) as [[k reply]|] eqn:E; [|reflexivity].
  apply find_some in E as [I K]. simpl in K. apply Nat.eqb_eq in K. subst. now apply faithful.
Qed.
Theorem physical_order_preserves_result s waves :
  stream_member answer accept s waves = collected inspect accept (inl s) (concat waves).
Proof.
  rewrite waves_match_full_member. unfold collected.
  assert (E : forall ps, collect_member answer ps = collect_member inspect ps).
  { induction ps as [|i ps IH]; [reflexivity|]. simpl. now rewrite exact_answer, IH. }
  now rewrite E.
Qed.
End Gather.

Print Assumptions success_covers.
Print Assumptions physical_order_preserves_result.
