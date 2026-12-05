(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Require Import CommittedWrite.
Import ListNotations.

(* One already applied prefix. id abstracts the full scoped operation key other
   than its TLS leaf; digest identifies its exact immutable request. The first
   decision for (leaf,id) wins, including refusals. An absent result does not
   mean that the leader refused, or even that an operation was uncommitted. *)
Record receipt := Receipt { peer:nat; id:nat; digest:nat; decided:outcome }.
Fixpoint first (actual key:nat) (history:list receipt) : option receipt :=
 match history with []=>None | r::rest =>
   if (actual =? peer r) && (key =? id r) then Some r else first actual key rest end.
Definition recover actual key hash history := match first actual key history with
 | Some r => if hash =? digest r then Some r else None | None=>None end.
Lemma first_identity actual key history r : first actual key history=Some r ->
 actual=peer r /\ key=id r.
Proof. induction history as [|x xs IH]; simpl; [discriminate|].
 destruct (_ && _) eqn:E; [|exact IH]. intros [= <-]. apply andb_true_iff in E.
 destruct E as [H K]; now apply Nat.eqb_eq in H,K. Qed.
Theorem historical_reply_exact actual key hash hist r :
 recover actual key hash hist=Some r -> actual=peer r /\ key=id r /\ hash=digest r.
Proof. unfold recover. destruct (first actual key hist) as [x|] eqn:E; [|discriminate].
 destruct (Nat.eqb_spec hash (digest x)); [|discriminate]. intros [= <-].
 now destruct (first_identity _ _ _ _ E) as [-> ->]. Qed.
Lemma first_prefix actual key hist later r : first actual key hist=Some r ->
 first actual key (hist++later)=Some r.
Proof. induction hist as [|x xs IH]; simpl; [discriminate|]. destruct (_ && _); auto. Qed.
Theorem historical_reply_persists actual key hash hist later r :
 recover actual key hash hist=Some r -> recover actual key hash (hist++later)=Some r.
Proof. unfold recover. destruct (first actual key hist) as [x|] eqn:E; [|discriminate].
 now rewrite (first_prefix _ _ _ later _ E). Qed.
