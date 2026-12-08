(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Collapse.
Import ListNotations.

Definition insert {A} (hole : A) off len (xs : list A) :=
  firstn off xs ++ repeat hole len ++ skipn off xs.

Theorem insert_length {A} (hole : A) off len xs :
  length (insert hole off len xs) = length xs + len.
Proof. unfold insert. rewrite !length_app, length_firstn, repeat_length, length_skipn. lia. Qed.

Theorem insert_source {A} (hole : A) off len i xs : off <= length xs ->
  nth_error (insert hole off len xs) i =
  if i <? off then nth_error xs i
  else if i <? off + len then Some hole else nth_error xs (i-len).
Proof.
  intro H. unfold insert. destruct (Nat.ltb_spec i off).
  - rewrite nth_error_app1 by (rewrite length_firstn; lia).
    rewrite <- (firstn_skipn off xs) at 2.
    rewrite nth_error_app1 by (rewrite length_firstn; lia). reflexivity.
  - rewrite nth_error_app2 by (rewrite length_firstn; lia).
    rewrite length_firstn, Nat.min_l by lia.
    destruct (Nat.ltb_spec i (off+len)).
    + rewrite nth_error_app1 by (rewrite repeat_length; lia).
      rewrite (nth_error_nth' _ hole) by (rewrite repeat_length; lia).
      now rewrite nth_repeat.
    + rewrite nth_error_app2, repeat_length by (try rewrite repeat_length; lia).
      rewrite skip_index. f_equal; lia.
Qed.

Definition attempt (supported : bool) off len (xs : list nat) :=
  if supported && (0 <? len) && (off <? length xs)
  then (true, insert 0 off len xs) else (false, xs).

Theorem refusal_unchanged supported off len before after :
  attempt supported off len before = (false, after) -> after = before.
Proof. unfold attempt. destruct (_ && _); congruence. Qed.

Theorem admitted_exact supported off len xs after :
  attempt supported off len xs = (true, after) <->
  supported = true /\ 0 < len /\ off < length xs /\ after = insert 0 off len xs.
Proof.
  unfold attempt. destruct (supported && (0 <? len) && (off <? length xs)) eqn:E.
  - rewrite !andb_true_iff, !Nat.ltb_lt in E. split; [inversion 1; tauto|].
    intros [_ [_ [_ ->]]]; reflexivity.
  - split; [discriminate|]. intros [S [L [O _]]].
    assert (T : supported && (0 <? len) && (off <? length xs) = true).
    { now rewrite !andb_true_iff, !Nat.ltb_lt. }
    congruence.
Qed.

Theorem aligned_insert u a b n :
  insert 0 (length a*u) (n*u) (expand u (a++b)) = expand u (a ++ repeat 0 n ++ b).
Proof.
  assert (R : expand u (repeat 0 n) = repeat 0 (n*u)).
  { induction n; [reflexivity|].
    change (repeat 0 u ++ expand u (repeat 0 n) = repeat 0 (u+n*u)).
    now rewrite IHn, repeat_app. }
  unfold insert. rewrite <- (expand_length u a).
  assert (A : forall x y, expand u (x++y) = expand u x ++ expand u y).
  { intros; unfold expand; apply flat_map_app. }
  rewrite !A, R.
  rewrite firstn_app, firstn_all, Nat.sub_diag. cbn. rewrite app_nil_r.
  rewrite skipn_app, skipn_all, Nat.sub_diag. reflexivity.
Qed.

(* The shared helper uses 64 KiB cells. The first 13 setups are also
   used by the collapse rows. Insertion adds an end-segment case before
   the offset-zero case. Stage 14 always starts with a fresh inode. *)
Definition insert_plan := firstn 13 Collapse.plan ++
  [Stage [Write 0 5; Sync] 3 2; Stage [Write 0 5; Sync] 0 2].
Definition pinned_write val xs op :=
  match op with Write p n => paint (fun _ => val) p n xs
  | Punch p n => paint (fun _ => 0) p n xs | _ => xs end.
Record observation := Observe {
  fresh : bool; operations : list op; start : nat; width : nat;
  before_image : list nat; after_image : list nat
}.
Fixpoint cases (keep synced : bool) index old stages :=
  match stages with
  | [] => []
  | s::rest =>
      let reset := negb keep || (index =? 0) || (index =? 13) in
      let prep := if synced then setup s else filter range_edit (setup s) in
      (* The last write of stage 13 explicitly syncs in the upstream helper,
         even with -d. Syncs are no-ops for this logical image projection. *)
      let prep := if negb synced && (index =? 12) then prep ++ [Sync] else prep in
      let before := fold_left (pinned_write 205) prep (extend5 (if reset then [] else old)) in
      let after := insert 0 (offset s) (amount s) before in
      Observe reset prep (offset s) (amount s) before after :: cases keep synced (S index) after rest
  end.
Definition schedule keep synced := cases keep synced 0 [] insert_plan.
Example four_schedules_have_fifteen_cases :
  forall keep sync, length (schedule keep sync) = 15.
Proof. now destruct keep, sync. Qed.
