(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The caller has parsed an unambiguous candidate and checked its immediate
   predecessor, Pool/member, destinations and epoch under import custody.
   The seal identifies that exact descriptor and its complete image. A tag
   on pages or body means the full required bytes independently verified
   against that descriptor. Erasure cannot create a valid tag. *)
Record Stamp := stamp { generation : nat; seal : nat }.
Definition stamp_eq a b := (generation a =? generation b) && (seal a =? seal b).

Record Copy := copy {
  header : option Stamp;
  pages : option Stamp;
  body : option Stamp;
}.
Definition missing := copy None None None.
Definition intact id := copy (Some id) (Some id) (Some id).
Definition part id observed :=
  match observed with Some value => stamp_eq id value | None => false end.
Definition complete id c := part id (header c) && part id (pages c) && part id (body c).
Definition survives id (copies : Copy * Copy) := complete id (fst copies) || complete id (snd copies).

Inductive Erasure := Keep | LoseFirst | LoseSecond.
Definition erase failure (copies : Copy * Copy) :=
  match failure with
  | Keep => copies
  | LoseFirst => (missing, snd copies)
  | LoseSecond => (fst copies, missing)
  end.

Inductive Outcome := Predecessor | Successor | Refuse.

(* This integer is supplied only by an independently durable floor, if one
   exists. The decoder cannot substitute the last process's ACK state.
   prior_exact and next_exact cover the remaining dependencies of each
   closure, including any inherited pages and retained lifetimes. *)
Definition recover floor prior next prior_exact next_exact prior_copies next_copies :=
  if survives next next_copies then
    if (floor <=? generation next) && next_exact then Successor else Refuse
  else if (floor <=? generation prior) && (survives prior prior_copies && prior_exact) then Predecessor
  else Refuse.

Lemma complete_intact id : complete id (intact id) = true.
Proof. unfold complete, intact, part, stamp_eq. simpl. now rewrite !Nat.eqb_refl. Qed.

Lemma survives_one_erasure id failure :
  survives id (erase failure (intact id, intact id)) = true.
Proof. destruct failure; unfold survives, erase; simpl; now rewrite !complete_intact. Qed.

Theorem two_complete_copies_cover_one_erasure prior next floor failure old :
  floor <= generation next ->
  recover floor prior next true true old (erase failure (intact next, intact next)) = Successor.
Proof. intros Floor. unfold recover. rewrite survives_one_erasure. now apply Nat.leb_le in Floor as ->. Qed.

Theorem partial_attempt_keeps_predecessor_when_its_copies_are_protected prior next failure attempt :
  survives next attempt = false ->
  recover (generation prior) prior next true true (erase failure (intact prior, intact prior)) attempt = Predecessor.
Proof. intros H. unfold recover. now rewrite H, Nat.leb_refl, survives_one_erasure. Qed.

Theorem replay_dependencies_cannot_be_replaced_by_complete_delta prior next old new floor :
  survives next new = true -> recover floor prior next true false old new = Refuse.
Proof. intro H. unfold recover. now rewrite H, andb_false_r. Qed.

Theorem verified_floor_prevents_fallback prior next old new floor prior_exact next_exact :
  generation prior < floor -> recover floor prior next prior_exact next_exact old new <> Predecessor.
Proof.
  intro H. apply Nat.leb_gt in H. unfold recover. rewrite H. simpl.
  destruct (survives next new), ((floor <=? generation next) && next_exact); discriminate.
Qed.

Theorem incomplete_attempt_cannot_hide_predecessor_damage prior next attempt :
  survives next attempt = false ->
  recover (generation prior) prior next false true (intact prior, intact prior) attempt = Refuse.
Proof. intro H. unfold recover. now rewrite H, Nat.leb_refl; destruct (survives prior (intact prior, intact prior)). Qed.

(* A recycled physical slot can retain bytes from an earlier attempt with
   the same generation. The full seal, not a physical slot or generation,
   must match in every checked component. *)
Theorem old_pages_cannot_complete_recycled_copy prior_attempt next_attempt :
  seal prior_attempt <> seal next_attempt ->
  complete next_attempt (copy (Some next_attempt) (Some prior_attempt) (Some next_attempt)) = false.
Proof.
  intro H. apply not_eq_sym, Nat.eqb_neq in H. unfold complete, part, stamp_eq. simpl.
  now rewrite H, andb_false_r, andb_false_r.
Qed.

Definition g1 := stamp 1 11.
Definition g2 := stamp 2 21.
Definition abandoned_g2 := stamp 2 20.
Definition g3 := stamp 3 31.
Definition partial_g2 := copy (Some g2) (Some g2) None.

(* Without protected generations across slot reuse, the next incomplete
   attempt can overwrite one of the acknowledged copies. Losing the other
   then loses all evidence needed to keep the last acknowledged state. *)
Example reuse_before_collecting_and_covering_the_previous_generation :
  recover 1 g1 g2 true true (intact g1, intact g1)
    (erase LoseFirst (intact g2, copy (Some g3) None None)) = Predecessor.
Proof. reflexivity. Qed.

Example reply_after_one_valid_copy_loses_acknowledged_data :
  recover 1 g1 g2 true true (intact g1, intact g1)
    (erase LoseFirst (intact g2, partial_g2)) = Predecessor.
Proof. reflexivity. Qed.

(* One surviving valid header does not certify durability. The same image
   is possible before ACK (body not persisted) and after ACK (both bodies
   lost). They need different answers if pre-ACK recovery must remain
   available. An independently surviving floor can refuse the second. *)
Definition ambiguous := (partial_g2, partial_g2).
Example two_body_erasures_without_a_floor_roll_back :
  recover 1 g1 g2 true true (intact g1, intact g1) ambiguous = Predecessor.
Proof. reflexivity. Qed.
Example two_body_erasures_with_a_floor_refuse :
  recover 2 g1 g2 true true (intact g1, intact g1) ambiguous = Refuse.
Proof. reflexivity. Qed.
(* Issuing a floor write in the same unordered batch makes this an
   admissible pre-acknowledgment cut as well. A higher floor is not free
   evidence that both redo copies already reached durable media. *)
Example unordered_floor_can_refuse_before_ack :
  recover 2 g1 g2 true true (intact g1, intact g1)
    (partial_g2, missing) = Refuse.
Proof. reflexivity. Qed.

Definition erase_body c := copy (header c) (pages c) None.
Definition unfinished_attempt := ambiguous.
Definition acknowledged_then_damaged := (erase_body (intact g2), erase_body (intact g2)).

Theorem identical_cut_requires_different_decisions (scan : Copy * Copy -> Outcome) :
  ~ (scan unfinished_attempt = Predecessor /\ scan acknowledged_then_damaged = Refuse).
Proof. intros [A B]. change (scan ambiguous = Predecessor) in A.
  change (scan ambiguous = Refuse) in B. congruence. Qed.

Example same_generation_does_not_authorize_abandoned_bytes :
  complete g2 (copy (Some g2) (Some g2) (Some abandoned_g2)) = false.
Proof. reflexivity. Qed.
Example two_incomplete_copies_do_not_form_a_complete_copy :
  survives g2 (partial_g2, copy None (Some g2) (Some g2)) = false.
Proof. reflexivity. Qed.

Theorem one_erasure_tolerance_requires_both_copies id a b :
  (forall failure, survives id (erase failure (a,b)) = true) <->
  complete id a = true /\ complete id b = true.
Proof.
  assert (M : complete id missing = false) by reflexivity.
  split.
  - intros H. pose proof (H LoseFirst) as B. pose proof (H LoseSecond) as A.
    change (complete id a || complete id missing = true) in A.
    change (complete id missing || complete id b = true) in B.
    rewrite M, orb_false_r in A. rewrite M, orb_false_l in B. auto.
  - intros [A B] failure. unfold survives. destruct failure.
    + change (complete id a || complete id b = true). now rewrite A, B.
    + change (complete id missing || complete id b = true). now rewrite M, B.
    + change (complete id a || complete id missing = true). now rewrite A, M.
Qed.

(* The two banks retain the two copies of the latest acknowledged image
   during an attempt at exactly the next generation. Protection can move
   to that bank only after it has a new verified, replayable closure. *)
Definition bank := Nat.odd.

Theorem next_generation_uses_the_other_bank n : bank (S n) <> bank n.
Proof. unfold bank. rewrite Nat.odd_succ, <- Nat.negb_odd. destruct (Nat.odd n); discriminate. Qed.

Theorem a_skipped_generation_reuses_the_protected_bank n : bank (S (S n)) = bank n.
Proof. unfold bank. apply Nat.odd_succ_succ. Qed.

(* Both copies of each generation occupy its own bank. An attempt can
   replace any subset of its own bank, but it does not touch the previous
   bank. Independent inherited bytes are still required by recover. *)
Definition Banks := ((Copy * Copy) * (Copy * Copy))%type.
Definition bank_at n (banks : Banks) := if bank n then snd banks else fst banks.
Definition write_bank n (copies : Copy * Copy) (banks : Banks) : Banks :=
  if bank n then (fst banks, copies) else (copies, snd banks).

Theorem next_attempt_preserves_acknowledged_bank n attempted banks :
  bank_at n (write_bank (S n) attempted banks) = bank_at n banks.
Proof.
  pose proof (next_generation_uses_the_other_bank n) as Other.
  unfold bank_at, write_bank. destruct (bank n), (bank (S n)); try contradiction; reflexivity.
Qed.

Example reusing_a_live_inherited_dependency_is_not_a_valid_replay :
  recover 2 g1 g2 true false (intact g1, intact g1) (intact g2, intact g2) = Refuse.
Proof. reflexivity. Qed.

Print Assumptions two_complete_copies_cover_one_erasure.
Print Assumptions partial_attempt_keeps_predecessor_when_its_copies_are_protected.
Print Assumptions replay_dependencies_cannot_be_replaced_by_complete_delta.
Print Assumptions verified_floor_prevents_fallback.
Print Assumptions old_pages_cannot_complete_recycled_copy.
Print Assumptions identical_cut_requires_different_decisions.
Print Assumptions one_erasure_tolerance_requires_both_copies.
Print Assumptions next_generation_uses_the_other_bank.
Print Assumptions a_skipped_generation_reuses_the_protected_bank.
Print Assumptions incomplete_attempt_cannot_hide_predecessor_damage.
Print Assumptions next_attempt_preserves_acknowledged_bank.
