From Stdlib Require Import List Bool Arith.
Import ListNotations.

Inductive request := FullSync (inode : nat) | DataSync | Write.

Fixpoint select (credit : nat) (seen : list nat) (queue : list request)
    : list request :=
  match credit, queue with
  | S remaining, FullSync inode :: rest =>
      if existsb (Nat.eqb inode) seen then []
      else FullSync inode :: select remaining (inode :: seen) rest
  | _, _ => []
  end.

Theorem selection_stops_at_boundary : forall queue seen credit,
  exists rest, queue = select credit seen queue ++ rest.
Proof.
  induction queue as [| op queue IH]; intros seen [| credit]; simpl;
    try (eexists; reflexivity).
  destruct op as [inode | |]; simpl; try (eexists; reflexivity).
  destruct (existsb (Nat.eqb inode) seen); simpl; try (eexists; reflexivity).
  destruct (IH (inode :: seen) credit) as [suffix H].
  exists suffix. now rewrite <- H.
Qed.

Theorem selection_is_bounded : forall queue seen credit,
  length (select credit seen queue) <= credit.
Proof.
  induction queue as [| op queue IH]; intros seen [| credit];
    simpl; try apply Nat.le_0_l.
  destruct op as [inode | |]; simpl; try apply Nat.le_0_l.
  destruct (existsb (Nat.eqb inode) seen); simpl; try apply Nat.le_0_l.
  apply le_n_S. apply IH.
Qed.

Definition may_reply (image_matches member_barrier selected final_barrier : bool) :=
  image_matches && member_barrier && selected && final_barrier.

Theorem batch_reply_needs_exact_image_and_barriers :
  forall image member root final, may_reply image member root final = true ->
    image = true /\ member = true /\ root = true /\ final = true.
Proof. unfold may_reply. intros [] [] [] []; simpl; intros H; try discriminate; auto. Qed.

Print Assumptions selection_stops_at_boundary.
Print Assumptions selection_is_bounded.
Print Assumptions batch_reply_needs_exact_image_and_barriers.
