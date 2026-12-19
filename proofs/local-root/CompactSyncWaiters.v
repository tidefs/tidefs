(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One admitted inode write owns these replies. The mount supplies unique
   request IDs and collects one exact publisher disposition for the flight. *)
Definition limit := 8.
Definition join (ids : list nat) (id : nat) :=
  if length ids <? limit then Some (ids ++ [id]) else None.
Inductive Disposition := Selected | Refused.
Definition reply := (nat * Disposition)%type.
Definition collect (flight result : nat) (ids : list nat) (d : Disposition) : list reply :=
  if flight =? result then map (fun id => (id, d)) ids else [].

Theorem admitted_reply_is_bounded ids id next :
  join ids id = Some next -> length next <= limit.
Proof.
  unfold join. destruct (length ids <? limit) eqn:E; try discriminate.
  inversion 1; subst. rewrite length_app; simpl. apply Nat.ltb_lt in E. lia.
Qed.
Theorem full_flight_refuses_without_admitting ids id :
  limit <= length ids -> join ids id = None.
Proof. unfold join. intros H. now rewrite (proj2 (Nat.ltb_ge _ _) H). Qed.
Theorem exact_collection_covers_all_waiters flight ids d :
  map fst (collect flight flight ids d) = ids.
Proof. unfold collect. rewrite Nat.eqb_refl. induction ids; simpl; congruence. Qed.
Theorem different_flight_cannot_reply flight result ids d :
  flight <> result -> collect flight result ids d = [].
Proof. unfold collect. intros H. now rewrite (proj2 (Nat.eqb_neq _ _) H). Qed.
Theorem refused_cannot_complete_successfully flight result ids id :
  ~ In (id, Selected) (collect flight result ids Refused).
Proof.
  unfold collect. destruct (flight =? result); simpl; try tauto.
  intro H. apply in_map_iff in H. destruct H as [? [H _]]. discriminate.
Qed.
Print Assumptions admitted_reply_is_bounded.
Print Assumptions full_flight_refuses_without_admitting.
Print Assumptions exact_collection_covers_all_waiters.
Print Assumptions different_flight_cannot_reply.
Print Assumptions refused_cannot_complete_successfully.
