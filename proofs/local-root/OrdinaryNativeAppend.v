(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import OrdinaryIntentBound.
Import ListNotations.

(* Exact frame authentication and the selected interval come from the
   existing selector. These abstract names denote the checked identities,
   not values supplied by the caller or evidence of collision resistance. *)
Record Anchor := {
  inode_birth : nat;
  base_version : nat
}.

Record Tail (Byte : Type) := {
  eof : nat;
  stamp : nat;
  appended : list Byte
}.
Arguments eof {Byte} _.
Arguments stamp {Byte} _.
Arguments appended {Byte} _.

Record Entry (Byte : Type) := {
  identity : Anchor;
  offset : nat;
  end_offset : nat;
  time : nat;
  payload : list Byte
}.
Arguments identity {Byte} _.
Arguments offset {Byte} _.
Arguments end_offset {Byte} _.
Arguments time {Byte} _.
Arguments payload {Byte} _.

Definition matches {Byte} (base : Anchor) (limit grain : nat)
    (prior : Tail Byte) (row : Entry Byte) :=
  (inode_birth (identity row) =? inode_birth base) &&
  (base_version (identity row) =? base_version base) &&
  (offset row =? eof prior) &&
  (0 <? length (payload row)) && (length (payload row) <=? grain) &&
  (eof prior + length (payload row) =? end_offset row) &&
  (end_offset row <=? limit) && (stamp prior <=? time row).

Definition step {Byte} base limit grain (prior : Tail Byte) (row : Entry Byte) :=
  if matches base limit grain prior row then
    Some {| eof := end_offset row; stamp := time row;
            appended := appended prior ++ payload row |}
  else None.

Fixpoint apply_rows {Byte} base limit grain (prior : Tail Byte)
    (rows : list (Entry Byte)) : option (Tail Byte) :=
  match rows with
  | [] => Some prior
  | row :: rest =>
    match step base limit grain prior row with
    | Some next => apply_rows base limit grain next rest
    | None => None
    end
  end.

(* Missing rows below [count] are a refusal, never a shorter history.
   [rows] are the checked entries from the selected interval in order.
   Bodies outside that interval need not be parsed to provide this input. *)
Definition recover_prefix {Byte} base limit grain max_rows count (prior : Tail Byte)
    (rows : list (Entry Byte)) :=
  if (count <=? max_rows) && (count <=? length rows) then
    apply_rows base limit grain prior (firstn count rows)
  else None.

Theorem admitted_step_exact {Byte} base limit grain (prior next : Tail Byte) row :
  step base limit grain prior row = Some next ->
  inode_birth (identity row) = inode_birth base /\
  base_version (identity row) = base_version base /\
  offset row = eof prior /\
  0 < length (payload row) <= grain /\
  eof next = eof prior + length (payload row) /\ eof next <= limit /\
  appended next = appended prior ++ payload row /\
  stamp prior <= stamp next /\ stamp next = time row.
Proof.
  unfold step. destruct (matches base limit grain prior row) eqn:H; [|discriminate].
  intros E; inversion E; subst next; clear E. simpl.
  unfold matches in H.
  repeat rewrite andb_true_iff in H.
  repeat match goal with H : _ /\ _ |- _ => destruct H end.
  repeat match goal with
  | H : (_ =? _) = true |- _ => apply Nat.eqb_eq in H
  | H : (_ <=? _) = true |- _ => apply Nat.leb_le in H
  | H : (_ <? _) = true |- _ => apply Nat.ltb_lt in H
  end.
  repeat split; auto; lia.
Qed.

Lemma apply_rows_size {Byte} base limit grain rows (prior next : Tail Byte) :
  apply_rows base limit grain prior rows = Some next ->
  length (appended next) <= length (appended prior) + length rows * grain /\
  eof next + length (appended prior) = eof prior + length (appended next) /\
  stamp prior <= stamp next.
Proof.
  revert prior. induction rows as [|row rest IH]; intros prior H; simpl in H.
  - inversion H; subst. simpl. lia.
  - destruct (step base limit grain prior row) as [middle|] eqn:E; [|discriminate].
    specialize (IH middle H).
    apply admitted_step_exact in E.
    destruct E as [_ [_ [_ [Hgrain [Hend [_ [Hbytes [Hstamp _]]]]]]]].
    rewrite Hbytes, length_app in IH. simpl. lia.
Qed.

Theorem selected_payload_is_bounded {Byte} base limit grain max_rows count
    (prior next : Tail Byte) rows :
  recover_prefix base limit grain max_rows count prior rows = Some next ->
  length (appended next) <= length (appended prior) + max_rows * grain /\
  eof next + length (appended prior) = eof prior + length (appended next) /\
  stamp prior <= stamp next.
Proof.
  unfold recover_prefix.
  destruct ((count <=? max_rows) && (count <=? length rows)) eqn:H; [|discriminate].
  apply andb_true_iff in H as [Hmax Hcount].
  apply Nat.leb_le in Hmax, Hcount.
  intros E. apply apply_rows_size in E as [Hbytes Hkeep].
  rewrite length_firstn, Nat.min_l in Hbytes by exact Hcount.
  split; [|exact Hkeep].
  apply Nat.mul_le_mono_r with (p := grain) in Hmax. lia.
Qed.

Theorem missing_selected_rows_refuse {Byte} base limit grain max_rows count (prior : Tail Byte) rows :
  length rows < count -> recover_prefix base limit grain max_rows count prior rows = None.
Proof.
  intros H. unfold recover_prefix.
  rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r. reflexivity.
Qed.

Theorem unselected_suffix_cannot_change_view {Byte} base limit grain max_rows
    (prior : Tail Byte) exact suffix :
  recover_prefix base limit grain max_rows (length exact) prior (exact ++ suffix) =
  recover_prefix base limit grain max_rows (length exact) prior exact.
Proof.
  unfold recover_prefix. rewrite length_app, Nat.leb_refl.
  rewrite (proj2 (Nat.leb_le _ _) (Nat.le_add_r (length exact) (length suffix))).
  rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. now rewrite app_nil_r.
Qed.

Lemma apply_rows_join {Byte} base limit grain (prior : Tail Byte) left right :
  apply_rows base limit grain prior (left ++ right) =
  match apply_rows base limit grain prior left with
  | Some intermediate => apply_rows base limit grain intermediate right
  | None => None
  end.
Proof.
  revert prior. induction left as [|row rest IH]; intro prior; simpl; [reflexivity|].
  destruct (step base limit grain prior row); auto.
Qed.

(* A selected-prefix append cannot use a slot if the covering graph or the
   clear still lacks credit. This reuses the byte/record quote instead of
   treating an EOF proof as proof of placement or allocation. *)
Theorem checked_and_quoted_append {Byte} base limit grain (prior next : Tail Byte) row
    entry fold clear available remaining :
  step base limit grain prior row = Some next ->
  admit entry fold clear available = Some remaining ->
  offset row = eof prior /\ eof next = eof prior + length (payload row) /\
  exists after_fold end_credit,
    spend fold remaining = Some after_fold /\ spend clear after_fold = Some end_credit.
Proof.
  intros Hstep Hcredit. apply admitted_step_exact in Hstep.
  destruct Hstep as [_ [_ [Hstart [_ [Hend _]]]]].
  repeat split; auto. eapply admitted_append_leaves_fold_and_cleanup; eauto.
Qed.

(* The publisher compares the exact authenticated coverage identity and
   the materialized append. The comparison does not permit the selected
   bytes to be patched over the covering root a second time. *)
Definition covered {Byte} (byte_eq : forall x y : Byte, {x = y} + {x <> y})
    expected_coverage actual_coverage (expected actual : Tail Byte) :=
  (expected_coverage =? actual_coverage) &&
  (eof expected =? eof actual) && (stamp expected =? stamp actual) &&
  (if list_eq_dec byte_eq (appended expected) (appended actual) then true else false).

Theorem clear_needs_exact_cover {Byte} byte_eq coverage actual_coverage
    (expected actual : Tail Byte) :
  covered byte_eq coverage actual_coverage expected actual = true <->
  actual_coverage = coverage /\ expected = actual.
Proof.
  unfold covered. repeat rewrite andb_true_iff.
  repeat rewrite Nat.eqb_eq.
  destruct (list_eq_dec byte_eq (appended expected) (appended actual)) as [H|H];
    split.
  - intros [[[Hcov Heof] Hstamp] _]. split; [symmetry; exact Hcov|].
    destruct expected, actual; simpl in *. subst. reflexivity.
  - intros [Hcov ->]. repeat split; auto.
  - intros [_ Hfalse]. discriminate.
  - intros [_ E]. subst. contradiction.
Qed.

(* The growth planner retains the full stable chunks. It copies at most
   one short base tail, then the new payload. This prices the replacement
   chunk bodies, not the work to authenticate the selected predecessor. *)
Definition chunk_count grain tail incoming :=
  if tail + incoming <=? grain then 1 else 2.

Theorem one_window_prices_two_chunk_bodies grain tail incoming limit header :
  tail < grain -> 0 < incoming <= limit -> limit <= grain ->
  chunk_count grain tail incoming <= 2 /\
  tail + incoming + chunk_count grain tail incoming * header
    <= tail + limit + 2 * header.
Proof.
  intros Htail Hin Hlimit. unfold chunk_count.
  destruct (tail + incoming <=? grain); simpl; lia.
Qed.

(* Charge fixed bodies, the map and layout for retained plus new rows, and
   the complete manifest. A quote may conservatively include both new
   chunks and two rows added for the initially empty file. The bounds for
   fixed, map, layout and manifest are obligations of their real encoders. *)
Definition fold_body_bytes fixed map layout manifest chunks :=
  fixed + map + layout + manifest + chunks.

Theorem shape_budget_covers_actual_bodies
    fixed map layout manifest chunks max_fixed max_map max_layout max_manifest max_chunks :
  fixed <= max_fixed -> map <= max_map -> layout <= max_layout ->
  manifest <= max_manifest -> chunks <= max_chunks ->
  fold_body_bytes fixed map layout manifest chunks <=
  fold_body_bytes max_fixed max_map max_layout max_manifest max_chunks.
Proof. unfold fold_body_bytes; lia. Qed.

Print Assumptions admitted_step_exact.
Print Assumptions selected_payload_is_bounded.
Print Assumptions missing_selected_rows_refuse.
Print Assumptions unselected_suffix_cannot_change_view.
Print Assumptions apply_rows_join.
Print Assumptions checked_and_quoted_append.
Print Assumptions clear_needs_exact_cover.
Print Assumptions one_window_prices_two_chunk_bodies.
Print Assumptions shape_budget_covers_actual_bodies.
