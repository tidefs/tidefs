(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool.
Import ListNotations.

(* One already-open regular inode, user.* only. Keys are interned byte
   strings; the caller distinguishes rejected names before assigning a key.
   Admission accounts for capacity outside this live map. *)
Section Attrs.
Context {value : Type}.
Definition table := nat -> option value.
Definition vacant : table := fun _ => None.
Definition assign (s : table) k v : table := fun j => if k =? j then v else s j.
Inductive edit := Upsert (v : value) | Remove.
Inductive fault := InvalidName | Missing | Denied.
Definition change (s : table) (name : option nat) (action : edit) (admitted : bool) : option fault * table :=
  match name with
  | None => (Some InvalidName, s)
  | Some k => match action with
    | Upsert v => if admitted then (None, assign s k (Some v)) else (Some Denied, s)
    | Remove => match s k with None => (Some Missing, s)
      | Some _ => if admitted then (None, assign s k None) else (Some Denied, s) end
    end
  end.

Theorem refuse_unchanged s name action admitted f next :
  change s name action admitted = (Some f, next) -> next = s.
Proof. destruct name as [k|], action, admitted; cbn; try destruct (s k); congruence. Qed.

Theorem set_changes_only_one s k v j :
  snd (change s (Some k) (Upsert v) true) j =
  if k =? j then Some v else s j.
Proof. reflexivity. Qed.

Theorem remove_changes_only_one s k j v : s k = Some v ->
  snd (change s (Some k) Remove true) j = if k =? j then None else s j.
Proof. intros E. cbn. now rewrite E. Qed.

Definition select (keys : list nat) (s : table) :=
  filter (fun k => match s k with Some _ => true | None => false end) keys.
Theorem list_exact keys s k : In k (select keys s) <-> In k keys /\ exists v, s k = Some v.
Proof.
  unfold select; rewrite filter_In; destruct (s k); split;
    intros [I A]; split; auto; try discriminate; eauto.
  destruct A as [? E]; discriminate.
Qed.

(* Removing an admitted batch cannot remove an unrelated binding, including
   the anchor that the row carries through insertion and removal at scale. *)
Definition clear keys (s : table) :=
  fold_left (fun state k => snd (change state (Some k) Remove true)) keys s.
Theorem clear_preserves_other keys s j : ~ In j keys -> clear keys s j = s j.
Proof.
  revert s; induction keys as [|k ks IH]; intros s H; [reflexivity|].
  cbn [clear fold_left]; fold (clear ks); rewrite IH by (intro I; apply H; now right).
  cbn [change]; destruct (s k) eqn:E; [|reflexivity].
  unfold snd, assign. destruct (Nat.eqb_spec k j); [subst; exfalso; apply H; now left|reflexivity].
Qed.
Theorem clear_removes_selected keys s j : In j keys -> clear keys s j = None.
Proof.
  revert s; induction keys as [|k ks IH]; intros s H; [contradiction|].
  cbn [clear fold_left]; fold (clear ks).
  destruct (in_dec Nat.eq_dec j ks) as [Present|Absent]; [now apply IH|].
  rewrite clear_preserves_other by exact Absent.
  destruct H as [->|H]; [|contradiction].
  cbn [change]; destruct (s j) eqn:E; [unfold snd, assign; now rewrite Nat.eqb_refl|exact E].
Qed.
End Attrs.

(* Model the admitted row schedule symbolically; a Zeroes count stands for
   every byte in the long value, not just its length. This plan has no
   embedded platform capacity promise. *)
Inductive fixture_value := Fish | Fish3 | Fish2 | Numbered (n : nat) | Zeroes (size : nat).
Definition add (s : @table fixture_value) k v := snd (change s (Some k) (Upsert v) true).
Definition remove (s : @table fixture_value) k := snd (change s (Some k) Remove true).
Definition record keys (s : @table fixture_value) := map (fun k => (k, s k)) (select keys s).
Definition snapshots count long :=
  let numbered := seq 3 count in
  let keys := 0 :: 1 :: 2 :: numbered in
  let one := add vacant 0 Fish in
  let replaced := add one 0 Fish3 in
  let two := add replaced 1 Fish2 in
  let anchor := remove two 0 in
  let full := fold_left (fun s i => add s i (Numbered (i-3))) numbered anchor in
  let drained := clear numbered full in
  let big := add drained 2 (Zeroes long) in
  map (record keys) [vacant; one; replaced; two; anchor; full; drained; big; remove big 2].
