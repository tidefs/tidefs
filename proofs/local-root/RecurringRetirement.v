(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One recurring immutable key on two fixed members. A generation stands for
   one exact receipt, not just its number. Only authenticated observations
   enter this model. A selected omission is not a readable copy. *)
Inductive custody := Pair | LeftOmitted | RightOmitted | Gone.
Record view := View { state : custody; generation : nat; live : bool }.
Inductive action := Retire (expected : nat) (on_left : bool)
                  | Install (next : nat) (left_verified right_verified : bool)
                  | Publish (expected : nat) | Release.

(* A step is a selected boundary, not a physical write. Retire requires
   authority to remove that exact birth; a split requires its witness.
   Release assumes the last reference and pin have actually gone. *)
Definition step v a :=
  let g := generation v in
  match a with
  | Retire expected on_left =>
      if live v || negb (expected =? g) then v else
      match state v, on_left with
      | Pair, true => View LeftOmitted g false
      | Pair, false => View RightOmitted g false
      | LeftOmitted, false | RightOmitted, true => View Gone g false
      | _, _ => v
      end
  | Install next l r =>
      match state v with
      | Gone => if (g <? next) && l && r then View Pair next false else v
      | _ => v
      end
  | Publish expected =>
      match state v with
      | Pair => if expected =? g then View Pair g true else v
      | _ => v
      end
  | Release => View (state v) g false
  end.
Definition safe v := live v = true -> state v = Pair.
Definition run := fold_left step.

Lemma one_step v a : safe v -> safe (step v a) /\ generation v <= generation (step v a).
Proof.
  destruct v as [s g b], a; unfold safe; cbn [step state generation live].
  - destruct b, (expected =? g), s, on_left; cbn; intuition (try discriminate; lia).
  - destruct s; cbn [state generation live]; try solve [intuition lia].
    destruct (g <? next) eqn:E, left_verified, right_verified; cbn;
      try apply Nat.ltb_lt in E; intuition (try discriminate; lia).
  - destruct s, (expected =? g); cbn; intuition lia.
  - intuition (try discriminate; lia).
Qed.

Theorem any_cut actions v : safe v ->
  safe (run actions v) /\ generation v <= generation (run actions v).
Proof.
  revert v. induction actions as [|a rest IH]; intros v H.
  - split; [exact H|apply Nat.le_refl].
  - destruct (one_step v a H) as [S G]. destruct (IH _ S) as [T L].
    split; [exact T|exact (Nat.le_trans _ _ _ G L)].
Qed.

(* Even after the new root releases the page again, an old quoted
   retirement cannot consume its replacement. A live bit alone fails. *)
Theorem stale_retirement_never_returns old next actions side : old < next ->
  let v := run actions (View Pair next false) in step v (Retire old side) = v.
Proof.
  intro H. pose proof (proj2 (any_cut actions (View Pair next false)
    ltac:(unfold safe; discriminate))) as G.
  cbn [generation] in G. intro v.
  assert (E : (old =? generation v) = false) by (apply Nat.eqb_neq; unfold v; lia).
  cbn [step]. rewrite E, Bool.orb_true_r. reflexivity.
Qed.

Example split_blocks_publication :
  run [Retire 7 true; Publish 7; Install 8 true true; Publish 8]
      (View Pair 7 false) = View LeftOmitted 7 false.
Proof. reflexivity. Qed.
Example finish_then_recreate :
  run [Retire 7 true; Retire 7 false; Install 8 true true; Publish 8; Retire 7 false]
      (View Pair 7 false) = View Pair 8 true.
Proof. reflexivity. Qed.
Example partial_recreation_does_not_publish :
  run [Install 8 true false; Publish 8] (View Gone 7 false) = View Gone 7 false.
Proof. reflexivity. Qed.

Print Assumptions any_cut.
Print Assumptions stale_retirement_never_returns.

(* Completion of a selected split is a separate owner turn. Model the
   exact current omission and receipt checks independently from discovery.
   A geometry quote is attached to the observed frontier. Losing a quote,
   a lease or the exact peer is refusal, not ordinary write admission. *)
Definition split_peer v : option bool :=
  match state v with LeftOmitted => Some false | RightOmitted => Some true | _ => None end.

Definition may_append v :=
  match state v with LeftOmitted | RightOmitted => false | _ => true end.

Definition finish_split v expected witness unheld same_frontier funded :=
  match split_peer v with
  | Some peer =>
      if witness && unheld && same_frontier && funded
      then step v (Retire expected peer) else v
  | None => v
  end.

Theorem completion_requires_exact_authority v expected witness unheld same_frontier funded :
  finish_split v expected witness unheld same_frontier funded <> v ->
  generation v = expected /\ live v = false /\ witness = true /\ unheld = true /\
  same_frontier = true /\ funded = true /\ state (finish_split v expected witness unheld same_frontier funded) = Gone.
Proof.
  destruct v as [s g b], s, witness, unheld, same_frontier, funded;
    cbn [finish_split split_peer state] ; try (intro F; contradiction);
    destruct b; cbn [step state generation live]; try (intro F; contradiction);
    destruct (expected =? g) eqn:E; try (intro F; contradiction);
    apply Nat.eqb_eq in E; intuition.
Qed.

Theorem split_cannot_append_even_if_its_peer_is_readable g (side : bool) :
  let v := View (if side then LeftOmitted else RightOmitted) g false in
  may_append v = false /\ step v (Install (S g) true true) = v.
Proof. now destruct side. Qed.

Theorem exact_funded_peer_completes_in_either_order g (side : bool) :
  let v := View (if side then LeftOmitted else RightOmitted) g false in
  finish_split v g true true true true = View Gone g false.
Proof. destruct side; cbn [finish_split split_peer step state generation live]; now rewrite Nat.eqb_refl. Qed.

Print Assumptions completion_requires_exact_authority.
Print Assumptions split_cannot_append_even_if_its_peer_is_readable.
Print Assumptions exact_funded_peer_completes_in_either_order.

(* Candidate stop: first repair the already selected mate, with no change
   to the member inventory choice. The peer's *prepared* plan never owns
   a write; an abandoned plan is recomputed from the same semantic state.
   'fits' compares the verified successor capacity against all obligations
   in that member's ledger. The other member does not contribute space. *)
Definition recover_omission v expected repaired witness unheld fresh free_on_peer held_on_peer :=
  finish_split v expected (repaired && witness) unheld fresh (held_on_peer <=? free_on_peer).

Theorem no_peer_completion_with_short_successor v g repaired exact unheld fresh free held :
  free < held -> recover_omission v g repaired exact unheld fresh free held = v.
Proof.
  intro H. assert (held <=? free = false) as No by (apply Nat.leb_gt; lia).
  unfold recover_omission, finish_split. rewrite No.
  destruct (split_peer v); now rewrite ?Bool.andb_false_r.
Qed.

Theorem cold_selector_cut_and_lease_loser v g exact fresh free held :
  recover_omission v g false exact true fresh free held = v /\
  recover_omission v g true exact false fresh free held = v.
Proof.
  unfold recover_omission, finish_split; destruct (split_peer v);
    cbn; now rewrite ?Bool.andb_false_r.
Qed.

Theorem second_stop_is_unpublished_and_idempotent g (left : bool) free held :
  held <= free ->
  let v := View (if left then LeftOmitted else RightOmitted) g false in
  let after := recover_omission v g true true true true free held in
  after = View Gone g false /\ step after (Publish g) = after /\
  recover_omission after g true true true true free held = after.
Proof.
  intro H. cbn zeta. unfold recover_omission.
  assert (held <=? free = true) as Y by now apply Nat.leb_le.
  rewrite Y. cbn [andb].
  rewrite exact_funded_peer_completes_in_either_order. now repeat split.
Qed.

Print Assumptions no_peer_completion_with_short_successor.
Print Assumptions cold_selector_cut_and_lease_loser.
Print Assumptions second_stop_is_unpublished_and_idempotent.
