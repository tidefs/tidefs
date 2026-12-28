(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The closure contains N independent funded rows. Each row carries the
   first and final accepted versions and the work it still owes. A wait
   follows its row, not the group that happened to be open at registration. *)
Module MountedReadyPartition.
Record Row := Edit { first : nat; last : nat; ticks : nat; charge : nat }.
Definition fits (through : nat) (r : Row) :=
  first r <= last r /\ (last r <= through \/ through < first r).
Definition obligation (through epoch : nat) (r : Row) :=
  if last r <=? through then epoch else S epoch.
Definition covered (verified : bool) (done needed : nat) := verified && (needed <=? done).
Theorem suffix_waits cut epoch row : fits cut row -> cut < first row ->
  covered true epoch (obligation cut epoch row) = false.
Proof. unfold fits, covered, obligation. intros H K. destruct (last row <=? cut) eqn:E.
  - apply Nat.leb_le in E. lia.
  - change ((S epoch <=? epoch) = false).
    apply Nat.leb_gt. lia.
Qed.
Theorem redirty_preserves_wait cut epoch a b :
  last a <= cut -> cut < first b -> fits cut b ->
  covered true epoch (obligation cut epoch a) = true /\
  covered true epoch (obligation cut epoch b) = false.
Proof. intros A B C. split.
  - unfold covered, obligation. rewrite (proj2 (Nat.leb_le _ _) A). simpl. apply Nat.leb_refl.
  - now apply suffix_waits.
Qed.
Theorem failure_not_coverage g h : covered false g h = false.
Proof. reflexivity. Qed.
Definition frontier cut epoch rows := fold_right Nat.max epoch (map (obligation cut epoch) rows).
Theorem global_requires_every_row cut epoch rows r done :
  In r rows -> covered true done (frontier cut epoch rows) = true ->
  covered true done (obligation cut epoch r) = true.
Proof. unfold covered, frontier. simpl. rewrite !Nat.leb_le.
  induction rows as [|x xs IH]; simpl; [tauto|].
  intros [E|H] K.
  - subst r. eapply Nat.le_trans; [apply Nat.le_max_l | exact K].
  - apply IH; [exact H |]. eapply Nat.le_trans; [apply Nat.le_max_r | exact K].
Qed.
Fixpoint cost (f : Row -> nat) (rows : list Row) :=
  match rows with nil => 0 | cons r rs => f r + cost f rs end.
Theorem exact_split f cut rows :
  cost f (filter (fun r => last r <=? cut) rows) +
  cost f (filter (fun r => negb (last r <=? cut)) rows) = cost f rows.
Proof. induction rows as [|r rs IH]; simpl; [reflexivity|].
  destruct (last r <=? cut); simpl; lia.
Qed.
Theorem rollback_floor selected live : selected <= live -> Nat.max selected live = live.
Proof. apply Nat.max_r. Qed.
End MountedReadyPartition.

(* Same-version mtime and ctime belong to write acceptance. A separate
   metadata operation is a real constraint: it is not proof of a later
   buffered overwrite and cannot be dropped from the cut. *)
Module WriteStamp.
Inductive Effect := Empty | ExistingHole | Recorded.
Definition admission e := match e with Recorded => 1 | _ => 0 end.
Definition handle e := match e with ExistingHole => 1 | _ => 0 end.
Definition stamps e := admission e + handle e.
Definition writes e := match e with Empty => 0 | _ => 1 end.
Theorem exactly_once e : stamps e = writes e.
Proof. destruct e; reflexivity. Qed.
Definition pure (edits metadata : nat) := Nat.eqb edits metadata.
Theorem recorded_prefix n : pure (S n) (n + stamps Recorded) = true.
Proof. unfold stamps, admission, handle, pure. apply Nat.eqb_eq. lia. Qed.
Theorem independent_metadata_is_not_a_write n m : 0 < m ->
  pure (S n) (n + stamps Recorded + m) = false.
Proof. unfold stamps, admission, handle, pure. intro H. apply Nat.eqb_neq. lia. Qed.
Print Assumptions exactly_once.
Print Assumptions recorded_prefix.
Print Assumptions independent_metadata_is_not_a_write.
End WriteStamp.
