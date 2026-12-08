(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Lia List.
Import ListNotations.

Record content_identity := {
  identity_inode : nat;
  identity_version : nat
}.

Definition same_identity (left right : content_identity) : Prop :=
  identity_inode left = identity_inode right /\
  identity_version left = identity_version right.

Record reservation := {
  reservation_first : nat;
  reservation_after : nat
}.

Definition valid_reservation (r : reservation) : Prop :=
  reservation_first r < reservation_after r.

Definition allocated_from (r : reservation) (id : content_identity) : Prop :=
  reservation_first r <= identity_inode id < reservation_after r.

Definition recovered_after (r : reservation) (id : content_identity) : Prop :=
  reservation_after r <= identity_inode id.

(* Current behavior has no durable high-water separating a prepared object
   from the first allocation after recovery.  The same identity can recur. *)
Example reuse_without_reservation :
  let prepared := {| identity_inode := 3; identity_version := 3 |} in
  let recovered := {| identity_inode := 3; identity_version := 3 |} in
  same_identity prepared recovered.
Proof. repeat split. Qed.

(* Reserving before prepublication makes every prepared inode lower than the
   recovery floor.  Recovery burns the unused suffix of that reservation. *)
Theorem reserved_preparation_never_aliases_recovery :
  forall r prepared recovered,
    valid_reservation r ->
    allocated_from r prepared ->
    recovered_after r recovered ->
    ~ same_identity prepared recovered.
Proof.
  intros r prepared recovered _ Hprepared Hrecovered [Hinode _].
  unfold allocated_from, recovered_after in *.
  lia.
Qed.

Definition key_alias (left right : content_identity) : Prop :=
  same_identity left right.

Theorem retained_prepared_key_is_disjoint_from_new_content :
  forall r prepared new_content,
    valid_reservation r ->
    allocated_from r prepared ->
    recovered_after r new_content ->
    ~ key_alias prepared new_content.
Proof.
  intros r prepared new_content Hr Hp Hn.
  apply (reserved_preparation_never_aliases_recovery r prepared new_content);
    assumption.
Qed.

(* The property is independent of whether the old namespace entry committed:
   prepared objects may remain, but they cannot identify a new inode. *)
Theorem discarding_namespace_does_not_require_discarding_prepared_content :
  forall r prepared retained new_content,
    In prepared retained ->
    valid_reservation r ->
    allocated_from r prepared ->
    recovered_after r new_content ->
    In prepared retained /\ ~ key_alias prepared new_content.
Proof.
  intros r prepared retained new_content Hin Hr Hp Hn.
  split; [exact Hin|].
  eapply retained_prepared_key_is_disjoint_from_new_content; eauto.
Qed.

Print Assumptions reserved_preparation_never_aliases_recovery.
Print Assumptions retained_prepared_key_is_disjoint_from_new_content.
Print Assumptions discarding_namespace_does_not_require_discarding_prepared_content.

(* A live namespace rollback need not burn the unused suffix: it must
   preserve the first ID after every inode already used for preparation. *)
Definition rollback_next (saved_next prepared_after : nat) : nat :=
  Nat.max saved_next prepared_after.

Theorem same_owner_rollback_never_reuses_prepared_inode :
  forall saved_next prepared_after prepared_inode,
    prepared_inode < prepared_after ->
    prepared_inode <> rollback_next saved_next prepared_after.
Proof. unfold rollback_next; intros; lia. Qed.

Print Assumptions same_owner_rollback_never_reuses_prepared_inode.

(* On the same inode, a crash can leave a prepared chunk or manifest under
   the next data version. The immutable store distinguishes an exact seal,
   a key conflict before publication, and a failure of authority or I/O.
   Only a conflict permits trying a higher version. *)
Inductive seal_observation := ExactSeal | OccupiedByOther | UnsafeToUse.
Definition next_content_version limit floor attempted : option nat :=
  let highest := Nat.max floor attempted in
  if highest <? limit then Some (S highest) else None.
Definition retry_content_version limit floor attempted observation :=
  match observation with
  | OccupiedByOther => next_content_version limit floor attempted
  | _ => None
  end.
Theorem retry_version_is_fresh limit floor attempted v obs inode :
  retry_content_version limit floor attempted obs = Some v ->
  obs = OccupiedByOther /\ floor < v /\ attempted < v /\ v <= limit /\
  ~ same_identity {|identity_inode:=inode; identity_version:=attempted|}
                  {|identity_inode:=inode; identity_version:=v|}.
Proof.
  destruct obs; simpl; try discriminate. unfold next_content_version.
  destruct (Nat.max floor attempted <? limit) eqn:B; try discriminate.
  apply Nat.ltb_lt in B. intros [= <-]. unfold same_identity; simpl; intuition lia.
Qed.
Theorem uncertain_or_exhausted_cannot_retry limit floor attempted obs :
  (obs = UnsafeToUse \/ limit <= Nat.max floor attempted) ->
  retry_content_version limit floor attempted obs = None.
Proof.
  intros [->|H]; [reflexivity|]. destruct obs; simpl; try reflexivity.
  unfold next_content_version. apply Nat.ltb_ge in H. now rewrite H.
Qed.
Print Assumptions retry_version_is_fresh.
Print Assumptions uncertain_or_exhausted_cannot_retry.
