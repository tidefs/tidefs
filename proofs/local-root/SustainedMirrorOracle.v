(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.

(* Each write value stands for an exact 4 KiB pattern, not a checksum.
   The oracle interprets completed write+fdatasync requests; it assumes the
   caller cut after the last reply and did not issue another mutation. *)
Definition image := nat -> nat.
Definition apply_page (first : nat) (prior : image) (page : nat) : image :=
  fun p => if p =? page then first + page else prior p.

Lemma pages_not_written first pages prior p :
  ~ In p pages -> fold_left (apply_page first) pages prior p = prior p.
Proof.
  revert prior. induction pages as [|page rest IH]; intros prior outside; simpl in *.
  - reflexivity.
  - rewrite IH by tauto. unfold apply_page.
    destruct (p =? page) eqn:equal; [| reflexivity].
    apply Nat.eqb_eq in equal. exfalso. apply outside. left. now symmetry.
Qed.

Lemma final_value_in_round first pages prior p :
  NoDup pages -> In p pages ->
  fold_left (apply_page first) pages prior p = first + p.
Proof.
  revert prior. induction pages as [|page rest IH]; intros prior unique inside.
  - inversion inside.
  - inversion unique as [|? ? outside rest_unique]; subst. simpl in inside |- *.
    destruct inside as [-> | inside].
    + rewrite pages_not_written by exact outside. unfold apply_page.
      now rewrite Nat.eqb_refl.
    + apply IH; assumption.
Qed.

Definition round first := fold_left (apply_page first) (seq 0 32).
Definition replays seeds rounds := fold_left (fun prior first => round first prior) rounds seeds.

Theorem last_acknowledged_round seeds prior_rounds first p :
  p < 32 -> replays seeds (prior_rounds ++ [first]) p = first + p.
Proof.
  intros inside. unfold replays; rewrite fold_left_app; simpl.
  unfold round. apply final_value_in_round; [apply seq_NoDup | apply in_seq; lia].
Qed.

Theorem all_untouched_pages_match_seed seeds rounds p :
  32 <= p -> replays seeds rounds p = seeds p.
Proof.
  intros outside. unfold replays. revert seeds.
  induction rounds as [|first rest IH]; intros seeds; simpl; [reflexivity|].
  rewrite IH. unfold round. apply pages_not_written.
  intro overlap. apply in_seq in overlap. lia.
Qed.

Print Assumptions last_acknowledged_round.
Print Assumptions all_untouched_pages_match_seed.
