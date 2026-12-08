(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool String.
Require Xattr.
Import ListNotations.
Local Open Scope string_scope.
Local Open Scope list_scope.

(* Updates in an acknowledged snapshot are absolute: None is a deletion,
   not a missing record. Neither a remove nor a replay changes an unrelated
   key. Keys can name dentries or attributes on a single inode. *)
Section Replay.
Context {value : Type}.
Definition table := @Xattr.table value.
Definition change := (nat * option value)%type.
Definition update (s : table) (e : change) := Xattr.assign s (fst e) (snd e).
Definition replay (s : table) (edits : list change) := fold_left update edits s.
Definition gather k (old : option (option value)) (e : change) :=
  if (fst e =? k)%nat then Some (snd e) else old.
Definition latest k (edits : list change) := fold_left (gather k) edits None.
Definition select (before : option value) (override : option (option value)) :=
  match override with Some v => v | None => before end.

Lemma fold_latest k edits before :
  fold_left (gather k) edits before =
  match latest k edits with Some v => Some v | None => before end.
Proof.
  revert before; induction edits as [|[j v] rest IH]; intros before; [reflexivity|].
  unfold latest at 1; cbn [fold_left]; fold (latest k rest).
  rewrite !IH. unfold gather; cbn. now destruct (latest k rest), (j =? k)%nat.
Qed.

Theorem replay_exact s edits k : replay s edits k = select (s k) (latest k edits).
Proof.
  revert s; induction edits as [|[j v] rest IH]; intros s; [reflexivity|].
  change (replay (Xattr.assign s j v) rest k = select (s k)
    (fold_left (gather k) rest (gather k None (j,v)))).
  rewrite IH, fold_latest. unfold select, Xattr.assign, gather. cbn.
  now destruct (latest k rest), (j =? k)%nat.
Qed.

Corollary replay_idempotent s edits k : replay (replay s edits) edits k = replay s edits k.
Proof. rewrite replay_exact, (replay_exact s). now destruct (latest k edits). Qed.

Corollary acknowledged_removal s edits k : latest k edits = Some None -> replay s edits k = None.
Proof. intros E. now rewrite replay_exact, E. Qed.
End Replay.

(* Bindings store one inode identity for each dentry. Compute the link count
   from the whole finite fixture; never carry a stale count in the dentry. *)
Definition links (s : @table nat) ino keys :=
  filter (fun k => match s k with Some i => (ino =? i)%nat | None => false end) keys.
Theorem links_exact s ino keys k : In k (links s ino keys) <-> In k keys /\ s k = Some ino.
Proof.
  unfold links. rewrite filter_In. destruct (s k); [rewrite Nat.eqb_eq|]; intuition congruence.
Qed.
Theorem removing_one_name_keeps_other (s : @table nat) name other ino : name <> other -> s other = Some ino ->
  replay s [(name, None)] other = Some ino.
Proof.
  intros N E. unfold replay, update, Xattr.assign; cbn.
  destruct (Nat.eqb_spec name other); congruence.
Qed.

Definition keys_065 : list string := ["foo"; "mydir"; "mydir/foo_2"; "mydir/foo_3";
  "hello"; "mydir/hello_2"; "mydir/x"; "mydir/x/y"; "mydir/x/y/z";
  "mydir/x/y/foo_y_link"; "mydir/x/y/z/foo_z_link"; "mydir/x/y/z/qwerty"].
Definition root_checkpoint : @table nat := replay Xattr.vacant [(0,Some 1);(1,Some 3)].
Definition acknowledged_tree := replay root_checkpoint [(2,Some 1);(3,Some 1);
  (4,Some 2);(5,Some 2);(6,Some 4);(7,Some 5);(8,Some 6);
  (9,Some 1);(10,Some 1);(11,Some 7)].
Definition after_unlink := replay acknowledged_tree [(0,None)].
Definition after_cleanup := replay after_unlink (map (fun n => (n,None)) [1;2;3;5;6;7;8;9;10;11]).
Definition ids := seq 0 (List.length keys_065).
Definition record_tree (s : @table nat) :=
  flat_map (fun '(k,name) => match s k with
    | None => [] | Some ino => [(name,ino,List.length (links s ino ids))] end) (combine ids keys_065).
Definition images_065 := map record_tree [acknowledged_tree; after_unlink; after_cleanup].
Definition payload_065 ino : option (nat * nat) :=
  match ino with 1 => Some (8192,170) | 2 => Some (65536,255) | 7 => Some (0,0) | _ => None end.
Example foo_count_then_unlink :
  links acknowledged_tree 1 ids = [0;2;3;9;10] /\ links after_unlink 1 ids = [2;3;9;10].
Proof. now split. Qed.
Example cleanup_keeps_only_hello : record_tree after_cleanup = [("hello",2,1)].
Proof. reflexivity. Qed.

(* The first cut follows fsync on foobar. The second follows fsync on
   qwerty after linking foobar. This is the row's required recovered view,
   not a guarantee that every kernel or all fsync calls flush other inodes. *)
Definition attrs_066 : @table string := replay Xattr.vacant
  [(0,Some "val1"); (1,Some "val2"); (2,Some "val3")].
Definition deleted_middle := replay attrs_066 [(1,None)].
Definition deleted_first := replay deleted_middle [(0,None)].
Definition record_attrs (s : @table string) :=
  flat_map (fun '(k,name) => match s k with
    | None => [] | Some v => [(name,v)] end)
  [(0,"user.attr1"); (1,"user.attr2"); (2,"user.attr3")].
Definition images_066 := map record_attrs [deleted_middle; deleted_first].
Example xattrs_after_both_cuts : images_066 =
  [[("user.attr1","val1"); ("user.attr3","val3")]; [("user.attr3","val3")]].
Proof. reflexivity. Qed.
