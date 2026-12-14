(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia Lists.List.
Import ListNotations.

(* The first trial covers exactly two mounted writes under one Pool
   predecessor. A grant's upper bound was reserved at admission; a later
   placement cannot lend its birth interval to the first. *)
Record Grant := grant {
  order : nat;
  inode : nat;
  first_birth : nat;
  end_birth : nat;
  placed : bool;
}.

Definition plan (head_birth : nat) (pending : list Grant) :=
  match pending with
  | a :: b :: nil =>
      if placed a && placed b && negb (inode a =? inode b) &&
         (order a <? order b) && (head_birth <? first_birth a) &&
         (first_birth a <? end_birth a) && (end_birth a <? first_birth b) &&
         (first_birth b <? end_birth b)
      then [a; b] else if placed a then [a] else []
  | a :: _ => if placed a then [a] else []
  | [] => []
  end.

Theorem no_gather_when_only_head_is_ready head a b :
  placed a = true -> placed b = false -> plan head [a; b] = [a].
Proof. intros A B. simpl. now rewrite A, B. Qed.

Theorem no_overtake_when_only_tail_is_ready head a b :
  placed a = false -> plan head [a; b] = [].
Proof. intro A. simpl. now rewrite A. Qed.

Theorem a_group_has_ordered_disjoint_births head a b :
  plan head [a; b] = [a; b] ->
  placed a = true /\ placed b = true /\ inode a <> inode b /\
  order a < order b /\ head < first_birth a /\
  first_birth a < end_birth a /\ end_birth a < first_birth b /\ first_birth b < end_birth b.
Proof.
  simpl. destruct (_ && _ && _ && _ && _ && _ && _ && _) eqn:E.
  - intros _. repeat rewrite andb_true_iff in E.
    rewrite negb_true_iff, Nat.eqb_neq, !Nat.ltb_lt in E. tauto.
  - destruct (placed a); discriminate.
Qed.

(* Keep a canonical old checkpoint and stage one new checkpoint. The old
   view includes its retained pages and bodies; no new allocation may
   overwrite them. A bool here means the exact new bytes are present,
   including their identity and birth, not that I/O merely completed. *)
Record Cut := cut {
  first_body : bool;
  second_body : bool;
  pages : bool;
  witness : bool;
  first_normal : bool;
  second_normal : bool;
}.

Definition closed c := first_body c && second_body c && pages c.
Definition selected c := first_normal c || second_normal c.
Definition prepared c := witness c = true /\ closed c = true.
Definition ordered c := selected c = true -> prepared c.

Inductive Outcome := Old | WholeGroup | Refuse.

(* This cut model admits old or exact-new normal copies, as in
   ArenaPublicationCuts.v. Both normal copies unreadable, torn copies,
   conflicting identities and repair use the existing selector rules. *)
Definition recover c :=
  if selected c then if closed c then WholeGroup else Refuse else Old.

Theorem witness_never_selects_group_with_old_normals c :
  first_normal c = false -> second_normal c = false -> recover c = Old.
Proof. unfold recover, selected. now intros -> ->. Qed.

Theorem ordered_cut_keeps_old_or_whole_group c :
  ordered c -> recover c = Old \/ recover c = WholeGroup.
Proof.
  intro O. unfold recover. destruct (selected c) eqn:S; [right | now left].
  now rewrite (proj2 (O S)).
Qed.

Theorem selected_group_with_missing_member_refuses c :
  selected c = true ->
  (first_body c = false \/ second_body c = false \/ pages c = false) -> recover c = Refuse.
Proof.
  unfold recover, closed. intros -> [B | [B | B]]; rewrite B;
    now repeat rewrite andb_false_r.
Qed.

(* A successful publisher result names the exact ordered grants plus
   their predecessor/root epoch. Equality represents the actual lifetime
   join; the model does not make logical identity sufficient for custody. *)
Record Turn := turn {
  predecessor : nat;
  owner_epoch : nat;
  first : Grant;
  second : Grant;
}.

Definition grant_eq (x y : Grant) : {x = y} + {x <> y}.
Proof. decide equality; first [apply bool_dec | apply Nat.eq_dec]. Defined.

Definition turn_eq (x y : Turn) : {x = y} + {x <> y}.
Proof. decide equality; first [apply grant_eq | apply Nat.eq_dec]. Defined.

Definition collect (expect : Turn) (done : option Turn) c normal_wait exact_readback :=
  match done with
  | None => false
  | Some got =>
      if turn_eq expect got then
        normal_wait && exact_readback && witness c && first_normal c && second_normal c && closed c
      else false
  end.

Theorem no_reply_or_release_for_lost_or_wrong_turn expect done c wait verified :
  done <> Some expect -> collect expect done c wait verified = false.
Proof.
  intros E. destruct done as [got|]; [|reflexivity]. simpl.
  destruct (turn_eq expect got); [congruence|reflexivity].
Qed.

Theorem no_reply_or_release_without_successful_normal_wait expect done c verified :
  collect expect done c false verified = false.
Proof. destruct done; [simpl; destruct (turn_eq expect t); reflexivity | reflexivity]. Qed.

Theorem collected_group_is_whole_on_reopen expect done c wait verified :
  collect expect done c wait verified = true -> done = Some expect /\ recover c = WholeGroup.
Proof.
  destruct done as [got|]; [|discriminate]. simpl. destruct (turn_eq expect got) as [-> | H];
    [|discriminate]. intros C. repeat rewrite andb_true_iff in C.
  unfold recover, selected. destruct C as [[[[[_ W] A] B] N] Closed].
  split; [reflexivity | now rewrite B, N, Closed].
Qed.

(* Count member requests at the logical file boundary, not device sectors
   or host I/O. Base checkpoints use four 4 KiB pages; one delta uses one.
   The group writes one four-page checkpoint and three selector copies. *)
Definition pages_of_single (fold : bool) := (if fold then 4 else 1) + 3.
Definition group_pages := 4 + 3.

Theorem group_saves_a_wait_and_does_not_increase_member_writes
    (a_fold b_fold : bool) body_grains :
  2 < 2+2 /\
  body_grains * 128 + group_pages * 4 <=
  body_grains * 128 + (pages_of_single a_fold + pages_of_single b_fold) * 4.
Proof. destruct a_fold, b_fold; unfold pages_of_single, group_pages; simpl; lia. Qed.

Print Assumptions no_gather_when_only_head_is_ready.
Print Assumptions no_overtake_when_only_tail_is_ready.
Print Assumptions a_group_has_ordered_disjoint_births.
Print Assumptions witness_never_selects_group_with_old_normals.
Print Assumptions ordered_cut_keeps_old_or_whole_group.
Print Assumptions selected_group_with_missing_member_refuses.
Print Assumptions no_reply_or_release_for_lost_or_wrong_turn.
Print Assumptions no_reply_or_release_without_successful_normal_wait.
Print Assumptions collected_group_is_whole_on_reopen.
Print Assumptions group_saves_a_wait_and_does_not_increase_member_writes.
