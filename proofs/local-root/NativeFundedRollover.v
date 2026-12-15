(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The framing is the same before and after the rollover: inventory and
   span placement change, not the Pool graph or receipt frontier. Bytes
   include the stop. Widths start at the successor's empty cursor. *)
Record Demand := { bytes : nat; births : nat }.
Record Window := { rows : nat; width : nat }.
Definition fits (record_limit append_limit reserve : nat) (d : Demand) (w : Window) : bool :=
  (rows w + births d <=? record_limit) &&
  (bytes d <=? Nat.min (width w) append_limit) &&
  (bytes d <=? width w - reserve).

Definition select_window limit cap reserve d (retiring retaining : option Window) : option Window :=
  let eligible := fun w => if fits limit cap reserve d w then Some w else None in
  let candidate c := match c with Some w => eligible w | None => None end in
  match candidate retiring with
  | Some w => Some w
  | None => candidate retaining
  end.

Theorem selection_funds_the_same_write : forall limit cap reserve d r k w,
  select_window limit cap reserve d r k = Some w ->
  rows w + births d <= limit /\
  bytes d <= Nat.min (width w) cap /\
  bytes d <= width w - reserve.
Proof.
  intros limit cap reserve d [r|] [k|] w H; unfold select_window in H; simpl in H;
    repeat match type of H with
    | context [if ?c then _ else _] => destruct c eqn:? in H
    end; try discriminate; inversion H; subst;
    match goal with F : fits _ _ _ _ _ = true |- _ =>
      unfold fits in F; repeat rewrite andb_true_iff in F;
      destruct F as [[A B] C]; repeat rewrite Nat.leb_le in *; auto
    end.
Qed.

(* The planner has no write effects; only the chosen plan may enter the
   existing selector protocol. Media failures after staging are separate. *)
Definition before_first_effect limit cap reserve d r k selected : nat :=
  match select_window limit cap reserve d r k with
  | None => selected
  | Some _ => S selected
  end.

Theorem no_funded_window_no_transition : forall limit cap reserve d r k selected,
  (forall w, r = Some w \/ k = Some w -> fits limit cap reserve d w = false) ->
  before_first_effect limit cap reserve d r k selected = selected.
Proof.
  intros limit cap reserve d [r|] [k|] selected H;
    unfold before_first_effect, select_window; simpl;
    try (rewrite (H r) by (left; reflexivity));
    try (rewrite (H k) by (right; reflexivity)); reflexivity.
Qed.
