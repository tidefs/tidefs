(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List Lia.
Import ListNotations.

(* Cells are non-overlapping allocator budgets. Rows are physical charges
   for assigned destinations. Assignment legality, disjoint reserved ranges,
   exact frame sizes, and completeness for a loss are external premises. *)
Definition plan := list (nat * nat).
Definition charge (cell : nat) (rows : plan) :=
  fold_right (fun row total => (if cell =? fst row then snd row else 0) + total) 0 rows.

Theorem overlapping_work_adds cell prior next :
  charge cell (prior ++ next) = charge cell prior + charge cell next.
Proof. induction prior as [|[dst bytes] rest IH]; simpl; [reflexivity|]. rewrite IH. lia. Qed.

Definition peak (cell : nat) (histories : list plan) :=
  fold_right (fun rows total => Nat.max (charge cell rows) total) 0 histories.

Lemma peak_fits_each_alternative cell histories capacity :
  peak cell histories <= capacity <->
  forall history, In history histories -> charge cell history <= capacity.
Proof.
  induction histories as [|first rest IH]; simpl.
  - split; [tauto|lia].
  - rewrite Nat.max_lub_iff, IH. split.
    + intros [First Rest] rows [Eq|Later]; [now subst|now apply Rest].
    + intros All. split; [apply All; now left|]. intros rows Later. apply All. now right.
Qed.

Definition known_cells (cells : list nat) (rows : plan) :=
  forallb (fun row => existsb (Nat.eqb (fst row)) cells) rows.

(* Outstanding allocations are charged in every alternative, even when
   the earlier operation has an uncertain outcome. Alternatives may share
   capacity only if at most one can become active; otherwise their joint
   demand belongs in one history. `capacity` is before these charges. *)
Definition funded (cells : list nat) (capacity : nat -> nat)
    (outstanding : plan) (histories : list plan) :=
  known_cells cells outstanding && forallb (known_cells cells) histories &&
  forallb (fun cell => charge cell outstanding + peak cell histories <=? capacity cell) cells.

Theorem funded_covers_each_complete_history cell cells capacity outstanding histories rows :
  funded cells capacity outstanding histories = true ->
  In cell cells -> In rows histories -> charge cell (outstanding ++ rows) <= capacity cell.
Proof.
  unfold funded. intros Fit Listed History. apply andb_true_iff in Fit as [_ Limits].
  apply forallb_forall with (x := cell) in Limits; [|exact Listed].
  apply Nat.leb_le in Limits. rewrite overlapping_work_adds.
  assert (Bound : charge cell rows <= peak cell histories).
  { apply peak_fits_each_alternative with (histories := histories); [reflexivity|exact History]. }
  lia.
Qed.

Theorem funded_history_cannot_spend_an_unlisted_cell cells capacity outstanding histories rows cell bytes :
  funded cells capacity outstanding histories = true ->
  In rows histories -> In (cell, bytes) (outstanding ++ rows) -> In cell cells.
Proof.
  unfold funded. intros Fit History Allocation.
  apply andb_true_iff in Fit as [Checks _]. apply andb_true_iff in Checks as [Prior Options].
  apply in_app_or in Allocation. apply forallb_forall with (x := rows) in Options; [|exact History].
  unfold known_cells in Prior, Options.
  assert (Known : existsb (Nat.eqb cell) cells = true).
  { destruct Allocation as [I|I]; [now apply forallb_forall with (x := (cell, bytes)) in Prior|
                                  now apply forallb_forall with (x := (cell, bytes)) in Options]. }
  apply existsb_exists in Known as [dst [InCells Equal]]. now apply Nat.eqb_eq in Equal as ->.
Qed.

(* Starting an admitted history converts credit into a concrete allocation
   charge. It cannot erase that charge: if the alternatives change, usage
   in physical bytes is unchanged until the allocator releases it. *)
Theorem outstanding_charge_bounds_any_new_alternative cell cells capacity prior active alternatives rows :
  funded cells capacity (prior ++ active) alternatives = true ->
  In cell cells -> In rows alternatives ->
  charge cell prior + charge cell active + charge cell rows <= capacity cell.
Proof.
  intros Fit Listed History.
  pose proof (funded_covers_each_complete_history _ _ _ _ _ _ Fit Listed History) as B.
  now rewrite !overlapping_work_adds in B.
Qed.

Example two_stripes_fit_alone_but_not_together :
  funded [0] (fun _ => 4) [] [[(0, 3)]] = true /\
  funded [0] (fun _ => 4) [] [[(0, 3); (0, 3)]] = false.
Proof. split; reflexivity. Qed.

Example alternatives_share_credit_only_before_an_overlapping_charge :
  funded [0] (fun _ => 4) [] [[(0, 3)]; [(0, 4)]] = true /\
  funded [0] (fun _ => 4) [(0, 3)] [[(0, 4)]] = false.
Proof. split; reflexivity. Qed.

Example capacity_on_an_unlisted_destination_is_not_credit :
  funded [0] (fun _ => 4) [] [[(1, 3)]] = false.
Proof. reflexivity. Qed.

(* Each row already due to a selected repair appears as outstanding or in
   the residual plan, not both. Moving a row into outstanding preserves
   the charge for that history. It proves nothing about other histories. *)
Theorem converting_a_reserved_prefix_preserves_the_history_charge cell prior prefix rest :
  charge cell (prior ++ (prefix ++ rest)) = charge cell ((prior ++ prefix) ++ rest).
Proof. now rewrite app_assoc. Qed.

Example a_alternate_destination_can_make_the_joint_plan_fit :
  funded [0; 1] (fun _ => 4) [] [[(0, 3); (0, 3)]] = false /\
  funded [0; 1] (fun _ => 4) [] [[(0, 3); (1, 3)]] = true.
Proof. split; reflexivity. Qed.
