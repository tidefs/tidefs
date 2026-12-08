(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import SparseTruncate.
Local Open Scope bool_scope.

(* One shared mapping with offset zero. This model covers the admitted
   in-file operations in the pinned histories, not virtual address placement,
   page-rounded access beyond EOF, or persistence after a crash. *)
Record view := View { image : file; mapping : option nat }.
Definition initial := View empty None.
Definition fill offset count byte f :=
  File (eof f) (fun i => if (offset <=? i) && (i <? offset + count)
                        then byte else cell f i).

Inductive command := Resize (size : nat) | Write (offset count byte : nat)
  | Map (size : nat) | Remap (size : nat) | MappedWrite (offset count byte : nat)
  | Flush (count : nat) | Unmap | Close.

Definition range size off count := off + count <=? size.
Definition transition v cmd : option view :=
  let f := image v in let m := mapping v in
  match cmd with
  | Resize n => Some (View (resize true n f) m)
  | Write off n byte =>
      if range (eof f) off n then Some (View (fill off n byte f) m) else None
  | Map n => match m with
      | None => if 0 <? n then Some (View f (Some n)) else None
      | Some _ => None end
  | Remap n => match m with
      | Some _ => if 0 <? n then Some (View f (Some n)) else None
      | None => None end
  | MappedWrite off n byte => match m with
      | Some size => if range size off n && range (eof f) off n
                     then Some (View (fill off n byte f) m) else None
      | None => None end
  | Flush n => match m with
      | Some size => if n <=? size then Some v else None
      | None => None end
  | Unmap => match m with Some _ => Some (View f None) | None => None end
  | Close => Some (View f None)
  end.

Fixpoint run v history :=
  match history with
  | nil => Some v
  | cmd :: tail => match transition v cmd with
    | Some next => run next tail | None => None end
  end.

Theorem remap_only_changes_view v n after : transition v (Remap n) = Some after ->
  image after = image v /\ mapping after = Some n.
Proof. simpl. destruct (mapping v), (0 <? n); congruence || (intro H; now inversion H). Qed.

Theorem resize_keeps_mapping v n :
  transition v (Resize n) = Some (View (resize true n (image v)) (mapping v)).
Proof. reflexivity. Qed.

Theorem mapped_write_exact v off n b after :
  transition v (MappedWrite off n b) = Some after ->
  exists size, mapping after = Some size /\ off+n <= size /\ off+n <= eof (image v) /\
  eof (image after) = eof (image v) /\
  forall i, read (image after) i =
    if (off <=? i) && (i <? off + n) then Some b else read (image v) i.
Proof.
  simpl. destruct (mapping v) as [s|] eqn:M; try discriminate.
  unfold range. destruct ((off+n <=? s) && (off+n <=? eof (image v))) eqn:R; try discriminate.
  apply andb_true_iff in R as [L E]. apply Nat.leb_le in L,E.
  intros H. inversion H; subst. exists s. repeat split; auto.
  intros i. unfold read, fill, cell; simpl.
  destruct ((off <=? i) && (i <? off+n)) eqn:T.
  - apply andb_true_iff in T as [_ B]. apply Nat.ltb_lt in B.
    assert (I : (i <? eof (image v)) = true) by (apply Nat.ltb_lt; lia).
    now rewrite I.
  - now destruct (i <? eof (image v)).
Qed.

Theorem regrowth_zero_through_same_mapping v cut grow i : cut <= i -> i < grow ->
  read (image (View (resize true grow (resize true cut (image v))) (mapping v))) i = Some 0.
Proof. simpl. apply resize_cannot_resurrect. Qed.

(* The adapter compares independent pre-/post-remount observations to the
   completed image. It does not derive the second observation from the first. *)
Definition expected history :=
  match run initial history with
  | Some v => match mapping v with None => Some (image v) | _ => None end
  | None => None end.
