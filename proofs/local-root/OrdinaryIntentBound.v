(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The models identify exact authenticated objects by abstract names. A
   decoder's guarantee that unequal tuples cannot share a valid name, and
   the media barriers that produce the copy patterns, are external. *)
Record Bound := {
  dataset : nat;
  root : nat;
  span : nat;
  stop : nat;
  head : nat
}.
Definition bound_eq (x y : Bound) : {x = y} + {x <> y}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Record Choice := { serial : nat; receipt : nat; pending : option Bound }.
Definition choice_eq (x y : Choice) : {x = y} + {x <> y}.
Proof.
  decide equality; try apply Nat.eq_dec.
  decide equality; apply bound_eq.
Defined.

Definition select_normals (a b : option Choice) : option Choice :=
  match a, b with
  | None, x | x, None => x
  | Some x, Some y =>
      if choice_eq x y then Some x
      else if S (serial x) =? serial y then Some y
      else if S (serial y) =? serial x then Some x else None
  end.

Definition select (a b witness : option Choice) : option Choice :=
  match a, b with
  | None, None => witness
  | _, _ =>
      match select_normals a b, witness with
      | Some x, Some w =>
          if serial x =? serial w then
            if choice_eq x w then Some x else None
          else if (S (serial x) =? serial w) || (S (serial w) =? serial x)
               then Some x else None
      | found, None => found
      | None, Some _ => None
      end
  end.

Definition intent_after (old : Choice) (next : Bound) : Choice :=
  {| serial := S (serial old); receipt := receipt old; pending := Some next |}.

Theorem prepare_does_not_replace_agreeing_normals old b :
  select (Some old) (Some old) (Some (intent_after old b)) = Some old.
Proof.
  simpl. destruct (choice_eq old old); [|contradiction].
  simpl. rewrite (proj2 (Nat.eqb_neq _ _) (Nat.neq_succ_diag_r (serial old))).
  now rewrite Nat.eqb_refl.
Qed.

Theorem acknowledged_bound_survives_one_lost_copy chosen :
  select None (Some chosen) (Some chosen) = Some chosen /\
  select (Some chosen) None (Some chosen) = Some chosen /\
  select (Some chosen) (Some chosen) None = Some chosen.
Proof.
  simpl. rewrite Nat.eqb_refl. destruct (choice_eq chosen chosen); auto.
  contradiction.
Qed.

Theorem agreeing_receipts_do_not_override_inconsistent_same_serial old alien :
  serial old = serial alien -> old <> alien ->
  select (Some old) (Some old) (Some alien) = None.
Proof.
  intros S H. simpl. destruct (choice_eq old old); [|contradiction].
  now rewrite S, Nat.eqb_refl; destruct (choice_eq old alien).
Qed.

Inductive View := Refuse | RootOnly | Replay (name : nat).
(* checked_end is the end of the contiguous validated raw prefix in the
   selected span. The independently checked head identity includes its
   digest and exact lifetime, not just the logical intent counter. *)
Definition recover (selected : option Choice) (actual_dataset actual_root actual_span checked_end : nat)
    (validated_head : option nat) : View :=
  match selected with
  | None => Refuse
  | Some c => match pending c with
    | None => RootOnly
    | Some b => match validated_head with
      | None => Refuse
      | Some h => if (dataset b =? actual_dataset) && (root b =? actual_root)
                    && (span b =? actual_span) && (stop b <=? checked_end)
                    && (head b =? h) then Replay h else Refuse
      end
    end
  end.

Theorem checked_end_must_cover_chosen_head old b d r s seen h :
  seen < stop b -> recover (Some (intent_after old b)) d r s seen h = Refuse.
Proof.
  intros H. destruct h as [h|]; simpl; auto.
  apply Nat.leb_gt in H. now rewrite H, !andb_false_r.
Qed.

Theorem newer_raw_head_cannot_shadow_exact_choice old b seen h :
  head b <> h ->
  recover (Some (intent_after old b)) (dataset b) (root b) (span b) seen (Some h) = Refuse.
Proof. intros H. simpl. rewrite (proj2 (Nat.eqb_neq _ _) H). now rewrite andb_false_r. Qed.

Theorem verified_prefix_does_not_depend_on_suffix old b seen :
  stop b <= seen ->
  recover (Some (intent_after old b)) (dataset b) (root b) (span b) seen (Some (head b)) = Replay (head b).
Proof. intros H. simpl. apply Nat.leb_le in H. now rewrite H, !Nat.eqb_refl. Qed.

Theorem absent_selector_is_not_an_empty_inventory d r s cursor h :
  recover None d r s cursor h = Refuse.
Proof. reflexivity. Qed.

Definition root_after (old : Choice) (new_receipt : nat) (coverage : option Bound) : Choice :=
  {| serial := S (serial old); receipt := new_receipt;
     pending := match pending old, coverage with
       | Some held, Some exact => if bound_eq held exact then None else Some held
       | held, _ => held
       end |}.

Theorem unrelated_root_selection_preserves_pending old b new_receipt :
  pending old = Some b -> pending (root_after old new_receipt None) = Some b.
Proof. simpl. now intros ->. Qed.

Theorem coverage_must_match_exact_pending_head old b wrong new_receipt :
  pending old = Some b -> b <> wrong ->
  pending (root_after old new_receipt (Some wrong)) = Some b.
Proof. simpl. intros -> H. destruct (bound_eq b wrong); congruence. Qed.

Theorem only_exact_coverage_clears_held_bound old b new_receipt :
  pending old = Some b -> pending (root_after old new_receipt (Some b)) = None.
Proof. simpl. intros ->. destruct (bound_eq b b); congruence. Qed.

Print Assumptions prepare_does_not_replace_agreeing_normals.
Print Assumptions acknowledged_bound_survives_one_lost_copy.
Print Assumptions agreeing_receipts_do_not_override_inconsistent_same_serial.
Print Assumptions checked_end_must_cover_chosen_head.
Print Assumptions newer_raw_head_cannot_shadow_exact_choice.
Print Assumptions verified_prefix_does_not_depend_on_suffix.
Print Assumptions absent_selector_is_not_an_empty_inventory.
Print Assumptions unrelated_root_selection_preserves_pending.
Print Assumptions coverage_must_match_exact_pending_head.
Print Assumptions only_exact_coverage_clears_held_bound.
