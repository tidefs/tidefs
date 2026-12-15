(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One Pool, one precharged full-grain overlay. The caller validates the
   exact dataset, range and write mode before admission. Bytes denotes the
   immutable content, including the fixed-scope inode edit. A revision is
   local to the live owner; neither acceptance nor freeze spends a birth. *)
Section OverwriteCut.
Context {Bytes : Type}.
Variable equal_bytes : forall a b : Bytes, {a = b} + {a <> b}.

Record Cut := { epoch : nat; revision : nat; value : Bytes }.

Definition same_cut (a b : Cut) : bool :=
  (epoch a =? epoch b) && (revision a =? revision b) &&
    if equal_bytes (value a) (value b) then true else false.

Lemma same_cut_exact a b : same_cut a b = true <-> a = b.
Proof.
  destruct a as [ae ar av], b as [be br bv].
  unfold same_cut; simpl.
  destruct (equal_bytes av bv) as [-> | different].
  - rewrite !andb_true_iff, !Nat.eqb_eq. split.
    + intros [[-> ->] _]; reflexivity.
    + intros H; inversion H; auto.
  - split; [now rewrite andb_false_r | intros H; inversion H; contradiction].
Qed.

Inductive Overlay := Empty | Dirty (latest : Cut) | Frozen (target : Cut) | Fenced.
Record Owner := { stable : Bytes; owner_epoch : nat; tail : nat; overlay : Overlay }.

Definition install o state :=
  {| stable := stable o; owner_epoch := owner_epoch o; tail := tail o; overlay := state |}.

Definition accept o (credited : bool) v : option Owner :=
  let next := S (tail o) in
  let c := {| epoch := owner_epoch o; revision := next; value := v |} in
  let accepted := {| stable := stable o; owner_epoch := owner_epoch o;
                     tail := next; overlay := Dirty c |} in
  match overlay o with
  | Empty => if credited then Some accepted else None
  | Dirty _ => Some accepted
  | Frozen _ | Fenced => None
  end.

Definition read o : option Bytes :=
  match overlay o with
  | Empty => Some (stable o)
  | Dirty c | Frozen c => Some (value c)
  | Fenced => None
  end.

Definition capture o : option (Owner * Cut) :=
  match overlay o with
  | Dirty c => Some (install o (Frozen c), c)
  | Empty | Frozen _ | Fenced => None
  end.

(* SelectedExact is evidence from the existing publisher: completed body,
   both barriers, verification, exact selector convergence and collection.
   Unknown includes a lost completion or any possible partial selection.
   Clean refusal is reported to the barrier; the accepted value stays live. *)
Inductive Outcome := CleanRefusal | Unknown | SelectedExact (observed : Cut).
Definition complete o result : Owner * bool :=
  match overlay o with
  | Frozen c =>
      match result with
      | CleanRefusal => (install o (Dirty c), false)
      | Unknown => (install o Fenced, false)
      | SelectedExact observed =>
          if same_cut c observed then
            ({| stable := value c; owner_epoch := owner_epoch o;
                tail := tail o; overlay := Empty |}, true)
          else (install o Fenced, false)
      end
  | Empty | Dirty _ | Fenced => (o, false)
  end.

Theorem no_credit_no_first_admission o v :
  overlay o = Empty -> accept o false v = None.
Proof. unfold accept. now intros ->. Qed.

Theorem replacement_visible_and_no_stable_change o o' credit v :
  accept o credit v = Some o' ->
  read o' = Some v /\ stable o' = stable o /\ tail o' = S (tail o).
Proof.
  unfold accept; destruct (overlay o), credit; intros H; try discriminate;
    inversion H; auto.
Qed.

Theorem later_whole_grain_replaces_pending o o1 o2 credit a b :
  accept o credit a = Some o1 -> accept o1 false b = Some o2 ->
  read o2 = Some b /\ stable o2 = stable o.
Proof.
  intros H G. apply replacement_visible_and_no_stable_change in H, G.
  destruct H as [_ [H _]], G as [R [G _]]. now rewrite G, H.
Qed.

Theorem capture_excludes_replacement o frozen c credit v :
  capture o = Some (frozen, c) ->
  accept frozen credit v = None /\ read frozen = read o /\ stable frozen = stable o.
Proof.
  unfold capture; destruct (overlay o) eqn:E; intros H; try discriminate.
  inversion H; subst. unfold accept, read, install; simpl. now rewrite E.
Qed.

Theorem sync_success_requires_exact_witness o frozen c outcome selected :
  capture o = Some (frozen, c) -> complete frozen outcome = (selected, true) ->
  outcome = SelectedExact c /\ stable selected = value c /\ overlay selected = Empty.
Proof.
  unfold capture; destruct (overlay o); intros H; try discriminate.
  inversion H; subst; clear H.
  destruct outcome; cbn [complete install overlay]; try discriminate.
  destruct (same_cut c observed) eqn:exact; intros E; try discriminate.
  apply same_cut_exact in exact. subst observed.
  inversion E; subst. repeat split.
Qed.

Theorem clean_refusal_preserves_live_and_stable o frozen c :
  capture o = Some (frozen, c) ->
  let refused := fst (complete frozen CleanRefusal) in
  read refused = read o /\ stable refused = stable o /\
  snd (complete frozen CleanRefusal) = false.
Proof.
  unfold capture; destruct (overlay o) eqn:E; intros H; try discriminate.
  inversion H; subst. unfold read, install; simpl. now rewrite E.
Qed.

Theorem uncertainty_cannot_restore_old_bytes o frozen c v credit :
  capture o = Some (frozen, c) ->
  let stopped := fst (complete frozen Unknown) in
  read stopped = None /\ accept stopped credit v = None /\
  snd (complete frozen Unknown) = false.
Proof.
  unfold capture; destruct (overlay o); intros H; try discriminate.
  inversion H; auto.
Qed.

Theorem wrong_completion_fences o frozen c observed :
  capture o = Some (frozen, c) -> observed <> c ->
  overlay (fst (complete frozen (SelectedExact observed))) = Fenced /\
  snd (complete frozen (SelectedExact observed)) = false.
Proof.
  unfold capture; destruct (overlay o); intros H different; try discriminate.
  inversion H; subst. cbn [complete install overlay fst snd].
  destruct (same_cut c observed) eqn:exact.
  - apply same_cut_exact in exact. exact (False_rect _ (different (eq_sym exact))).
  - split; reflexivity.
Qed.
End OverwriteCut.

(* Body placements, publications, and waits in the proposed operation
   count, without a pressure drain or a fold-only turn. The model does
   not derive these counts from the mounted implementation. *)
Definition per_write_cost n := (n, n, 2 * n).
Definition latest_cut_cost n :=
  match n with 0 => (0, 0, 0) | S _ => (1, 1, 2) end.

Theorem one_write_saves_no_turn : latest_cut_cost 1 = per_write_cost 1.
Proof. reflexivity. Qed.

Theorem replacement_saves_body_and_barrier_turns count :
  1 < count ->
  latest_cut_cost count = (1, 1, 2) /\
  fst (fst (latest_cut_cost count)) < fst (fst (per_write_cost count)) /\
  snd (fst (latest_cut_cost count)) < snd (fst (per_write_cost count)) /\
  snd (latest_cut_cost count) < snd (per_write_cost count).
Proof.
  destruct count as [|n]; intro more; [lia |].
  change ((1, 1, 2) = (1, 1, 2) /\ 1 < S n /\ 1 < S n /\ 2 < 2 * S n).
  repeat split; lia.
Qed.

Print Assumptions later_whole_grain_replaces_pending.
Print Assumptions capture_excludes_replacement.
Print Assumptions sync_success_requires_exact_witness.
Print Assumptions clean_refusal_preserves_live_and_stable.
Print Assumptions uncertainty_cannot_restore_old_bytes.
Print Assumptions wrong_completion_fences.
Print Assumptions replacement_saves_body_and_barrier_turns.
