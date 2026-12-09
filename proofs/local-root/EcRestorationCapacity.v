(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool List Lia.
Import ListNotations.

(* Cells are non-overlapping allocator budgets. Rows are physical charges
   for assigned destinations. This arithmetic needs complete plans; the
   coverage check below derives the rows from required work. *)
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

(* The authoritative inventory supplies a duplicate-free, canonical work
   list for one exact loss history. A work ID identifies a particular shard
   in a particular stripe incarnation, not just its ordinal in the codec.
   Each proposed pair is (work ID, destination cell). `cost` supplies the
   exact physical charge for that work and eligible cell, or refuses. *)
Fixpoint covered_charges (cost : nat -> nat -> option nat)
    (required : list nat) (proposed : list (nat * nat)) : option plan :=
  match required, proposed with
  | [], [] => Some []
  | need :: rest, (work, cell) :: later =>
      if work =? need then
        match cost work cell with
        | Some bytes => option_map (cons (cell, bytes)) (covered_charges cost rest later)
        | None => None
        end
      else None
  | _, _ => None
  end.

Theorem charged_assignment_covers_the_exact_work cost required proposed rows :
  covered_charges cost required proposed = Some rows ->
  map fst proposed = required /\
  Forall2 (fun move row => fst row = snd move /\ cost (fst move) (snd move) = Some (snd row))
    proposed rows.
Proof.
  revert proposed rows. induction required as [|need rest IH];
    intros [|[work cell] later] rows Check; cbn in Check; try discriminate.
  - inversion Check; subst. split; constructor.
  - destruct (work =? need) eqn:Match; [|discriminate].
    apply Nat.eqb_eq in Match. subst work.
    destruct (cost need cell) as [bytes|] eqn:Cost; [|discriminate].
    destruct (covered_charges cost rest later) as [tail|] eqn:Tail;
      cbn in Check; [|discriminate].
    inversion Check; subst rows. destruct (IH _ _ Tail) as [Work Rows].
    split; cbn; [now rewrite Work|]. constructor; [now split|exact Rows].
Qed.

Theorem charged_assignment_has_no_duplicate_work cost required proposed rows :
  NoDup required -> covered_charges cost required proposed = Some rows ->
  NoDup (map fst proposed).
Proof. intros Unique Checked. now rewrite (proj1 (charged_assignment_covers_the_exact_work _ _ _ _ Checked)). Qed.

Theorem covered_funded_history_covers_work_and_capacity
    cost required proposed rows cells capacity outstanding histories :
  covered_charges cost required proposed = Some rows ->
  funded cells capacity outstanding histories = true -> In rows histories ->
  map fst proposed = required /\
  forall cell, In cell cells -> charge cell (outstanding ++ rows) <= capacity cell.
Proof.
  intros Covered Funded History. split.
  - exact (proj1 (charged_assignment_covers_the_exact_work _ _ _ _ Covered)).
  - intros cell Listed.
    exact (funded_covers_each_complete_history cell cells capacity outstanding histories rows
      Funded Listed History).
Qed.

Example funding_alone_can_pass_an_omitted_shard :
  funded [0] (fun _ => 4) [] [[(0, 3)]] = true /\
  covered_charges (fun _ _ => Some 3) [0; 1] [(0, 0)] = None.
Proof. split; reflexivity. Qed.

Example a_duplicate_cannot_stand_in_for_another_shard :
  covered_charges (fun _ _ => Some 3) [0; 1] [(0, 0); (0, 1)] = None.
Proof. reflexivity. Qed.

Example a_known_cell_need_not_be_eligible_for_this_work :
  covered_charges (fun _ cell => if cell =? 1 then Some 3 else None)
    [0] [(0, 0)] = None.
Proof. reflexivity. Qed.

Example a_complete_assignment_still_needs_joint_space :
  covered_charges (fun _ _ => Some 3) [0; 1] [(0, 0); (1, 0)] = Some [(0, 3); (0, 3)] /\
  funded [0; 1] (fun _ => 4) [] [[(0, 3); (0, 3)]] = false /\
  covered_charges (fun _ _ => Some 3) [0; 1] [(0, 0); (1, 1)] = Some [(0, 3); (1, 3)] /\
  funded [0; 1] (fun _ => 4) [] [[(0, 3); (1, 3)]] = true.
Proof. repeat split; reflexivity. Qed.

Print Assumptions charged_assignment_covers_the_exact_work.
Print Assumptions charged_assignment_has_no_duplicate_work.
Print Assumptions covered_funded_history_covers_work_and_capacity.
