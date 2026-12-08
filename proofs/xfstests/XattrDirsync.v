(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Xattr SparseTruncate ByteRanges DataRecovery.
Local Open Scope bool_scope.
Set Warnings "-abstract-large-number".

(* Names are separate from tables indexed by inode. The caller retains the
   old target inode while its descriptor remains open. *)
Definition names := nat -> option nat.
Definition attrs := nat -> @table (list nat).
Definition rebind (ns : names) from to :=
  match ns from with
  | None => ns
  | Some id => if from =? to then ns else Xattr.assign (Xattr.assign ns from None) to (Some id)
  end.
Definition by_name (ns : names) (a : attrs) name key :=
  match ns name with None => None | Some id => a id key end.
Definition edit_inode (a : attrs) id key action admitted :=
  let '(fault,next) := Xattr.change (a id) key action admitted in
  (fault, fun j => if id =? j then next else a j).

Theorem rebind_missing_preserves ns from to : ns from = None -> rebind ns from to = ns.
Proof. intro H. unfold rebind. now rewrite H. Qed.
Theorem rebind_keeps_source_identity ns from to id :
  ns from = Some id -> rebind ns from to to = Some id.
Proof. intro H. unfold rebind. rewrite H. destruct (Nat.eqb_spec from to) as [->|N]; [exact H|].
  unfold assign. now rewrite Nat.eqb_refl. Qed.
Theorem rebind_empties_old_name ns from to id :
  ns from = Some id -> from <> to -> rebind ns from to from = None.
Proof. intros H N. unfold rebind, assign. rewrite H, (proj2 (Nat.eqb_neq from to) N).
  rewrite (proj2 (Nat.eqb_neq to from)) by congruence. now rewrite Nat.eqb_refl. Qed.
Theorem edit_does_not_cross_inode a id other key action admitted j : id <> other ->
  snd (edit_inode a id key action admitted) other j = a other j.
Proof. intros H. unfold edit_inode. destruct (change (a id) key action admitted).
  cbn. now rewrite (proj2 (Nat.eqb_neq id other) H). Qed.
Theorem refused_edit_keeps_all_attrs a id key action admitted err next :
  edit_inode a id key action admitted = (Some err,next) -> forall i k, next i k = a i k.
Proof. unfold edit_inode. destruct (change (a id) key action admitted) as [f t] eqn:E.
  intros H; inversion H; subst. apply refuse_unchanged in E; subst.
  intros i k. destruct (Nat.eqb_spec id i); congruence. Qed.
Theorem rebind_observes_current_source_attrs ns a from to id key action admitted k :
  ns from = Some id ->
  by_name (rebind ns from to) (snd (edit_inode a id key action admitted)) to k =
  snd (change (a id) key action admitted) k.
Proof. intro H. unfold by_name. rewrite (rebind_keeps_source_identity _ _ _ _ H).
  unfold edit_inode. destruct (change (a id) key action admitted).
  cbn. now rewrite Nat.eqb_refl. Qed.

(* Acknowledged file durability is a distinct obligation from directory
   durability. In particular a directory commit cannot clear dirty file
   data or manufacture a file receipt. The model retains the guaranteed
   image, without ruling out early durability. *)
Record timeline := Timeline { live : file; saved : file; committed_directory : bool }.
Definition write_file f t := Timeline f (saved t) (committed_directory t).
Definition directory_receipt t := Timeline (live t) (saved t) true.
Definition file_receipt t := Timeline (live t) (live t) (committed_directory t).
Definition recover t := Timeline (saved t) (saved t) (committed_directory t).

Theorem directory_receipt_preserves_live_and_saved t :
  live (directory_receipt t) = live t /\ saved (directory_receipt t) = saved t.
Proof. split; reflexivity. Qed.
Theorem pending_write_survives_interleaved_receipt t f :
  live (recover (file_receipt (directory_receipt (write_file f t)))) = f.
Proof. reflexivity. Qed.
Theorem guaranteed_image_without_file_receipt t f :
  live (recover (directory_receipt (write_file f t))) = saved t.
Proof. reflexivity. Qed.
Theorem repeat_recovery_unchanged t : recover (recover t) = recover t.
Proof. reflexivity. Qed.

Definition boundary := 8192.
Definition base_image := DataRecovery.solid boundary 170.
Definition final_image := write_run boundary boundary 187 base_image.
Definition recovered_073 := live (recover (file_receipt (directory_receipt
  (write_file final_image (file_receipt (write_file base_image (Timeline empty empty false))))))).
Theorem recovery_eof : eof recovered_073 = boundary + boundary.
Proof. reflexivity. Qed.
Theorem all_recovered_bytes i : read recovered_073 i =
  if i <? boundary then Some 170 else if i <? (boundary + boundary) then Some 187 else None.
Proof.
  unfold recovered_073. rewrite pending_write_survives_interleaved_receipt.
  unfold final_image. rewrite write_run_reads by (apply Nat.neq_0_lt_0; discriminate).
  assert (M: Nat.max (eof base_image) (boundary + boundary) = boundary + boundary).
  { change (Nat.max boundary (boundary + boundary) = boundary + boundary). apply Nat.max_r, Nat.le_add_r. }
  rewrite M. unfold contains, cell, base_image, solid; cbn [contents eof].
  destruct (Nat.ltb_spec i boundary) as [I|I].
  - rewrite (proj2 (Nat.leb_gt boundary i) I).
    rewrite (proj2 (Nat.ltb_lt i (boundary + boundary))) by lia.
    reflexivity.
  - rewrite (proj2 (Nat.leb_le boundary i) I).
    now destruct (i <? boundary + boundary).
Qed.

Definition expected_073 i := read recovered_073 i.
Definition expected_eof_073 := eof recovered_073.
