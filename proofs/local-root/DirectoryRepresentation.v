(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Rows are decoded directory entries. References stand for full, scoped
   digests over serialized immutable pages. The resolver supplies bytes only
   after the expected identity and framing have been checked. *)
Section Directory.
Context {Row Ref : Type}.
Variable encoded_size : list Row -> nat.
Variable identity : list Row -> Ref.
Variable ref_eq : forall a b : Ref, {a = b} + {a <> b}.
Variable resolve : Ref -> option (list Row).

Inductive representation := Inline (rows : list Row) | Indexed (leaves : list Ref).

Definition select_representation inline_limit rows refs :=
  if encoded_size rows <=? inline_limit then Inline rows else Indexed refs.

Definition read_leaf page_limit r :=
  match resolve r with
  | Some rows =>
      if ref_eq (identity rows) r then
        if (0 <? length rows) && (encoded_size rows <=? page_limit)
        then Some rows else None
      else None
  | None => None
  end.

Fixpoint read_leaves page_limit refs :=
  match refs with
  | [] => Some []
  | r :: rest =>
      match read_leaf page_limit r, read_leaves page_limit rest with
      | Some rows, Some tail => Some (rows ++ tail)
      | _, _ => None
      end
  end.

Definition recover inline_limit page_limit directory :=
  match directory with
  | Inline rows => if encoded_size rows <=? inline_limit then Some rows else None
  | Indexed refs => read_leaves page_limit refs
  end.

Theorem small_view_has_no_page_dependency inline_limit page_limit rows refs :
  encoded_size rows <= inline_limit ->
  recover inline_limit page_limit (select_representation inline_limit rows refs) = Some rows.
Proof.
  intros Bound. apply Nat.leb_le in Bound. unfold select_representation.
  rewrite Bound. simpl. now rewrite Bound.
Qed.

Theorem large_view_cannot_choose_inline inline_limit rows refs :
  inline_limit < encoded_size rows ->
  select_representation inline_limit rows refs = Indexed refs.
Proof. intros Bound. apply Nat.leb_gt in Bound. unfold select_representation. now rewrite Bound. Qed.

Theorem complete_partition_recovers_its_exact_order page_limit (pages : list (list Row)) :
  Forall (fun rows => resolve (identity rows) = Some rows /\
                      0 < length rows /\ encoded_size rows <= page_limit) pages ->
  read_leaves page_limit (map identity pages) = Some (concat pages).
Proof.
  intro Exists. induction Exists as [|rows rest [Found [Nonempty Bounded]] _ IH]; simpl.
  - reflexivity.
  - unfold read_leaf. rewrite Found.
    destruct (ref_eq (identity rows) (identity rows)); [|contradiction].
    apply Nat.ltb_lt in Nonempty. apply Nat.leb_le in Bounded.
    now rewrite Nonempty, Bounded, IH.
Qed.

Theorem selected_view_refuses_a_missing_or_wrong_page inline_limit page_limit refs r :
  In r refs -> (forall rows, resolve r = Some rows -> identity rows <> r) ->
  recover inline_limit page_limit (Indexed refs) = None.
Proof.
  simpl. induction refs as [|current rest IH]; simpl; [tauto|].
  intros [Same|Member] Wrong.
  - subst. unfold read_leaf. destruct (resolve r) as [rows|] eqn:Found; [|reflexivity].
    destruct (ref_eq (identity rows) r) as [Exact|]; [|reflexivity].
    exfalso. exact (Wrong rows eq_refl Exact).
  - rewrite (IH Member Wrong). now destruct (read_leaf page_limit current).
Qed.

(* Promotion commits a new directory root and one scoped leaf together.
   The ordinal contents of the old rows are unchanged by this transition. *)
Theorem promote_and_recover_exact_rows inline_limit page_limit old added tail :
  inline_limit < encoded_size ((old ++ [added]) ++ tail) ->
  encoded_size ((old ++ [added]) ++ tail) <= page_limit ->
  resolve (identity ((old ++ [added]) ++ tail)) = Some ((old ++ [added]) ++ tail) ->
  recover inline_limit page_limit
    (select_representation inline_limit ((old ++ [added]) ++ tail)
       [identity ((old ++ [added]) ++ tail)]) = Some ((old ++ [added]) ++ tail).
Proof.
  intros Wide Fits Bound. rewrite large_view_cannot_choose_inline by exact Wide.
  change (read_leaves page_limit (map identity [((old ++ [added]) ++ tail)]) = Some ((old ++ [added]) ++ tail)).
  rewrite complete_partition_recovers_its_exact_order.
  - simpl. now rewrite app_nil_r.
  - constructor; [|constructor]. split; [exact Bound|].
    split; [|exact Fits]. rewrite app_length, app_length. simpl. lia.
Qed.

(* Final selection, not completing a write, changes which view may recover.
   Staging must not overwrite any reference in the retained predecessor. *)
Theorem unselected_pages_do_not_change_predecessor page_limit lookup before :
  (forall r, In r before -> lookup r = read_leaf page_limit r) ->
  fold_right (fun r result =>
    match lookup r, result with Some a, Some b => Some (a ++ b) | _, _ => None end)
    (Some []) before = recover 0 page_limit (Indexed before).
Proof.
  intros Same. simpl. induction before as [|r rest IH]; simpl; [reflexivity|].
  rewrite (Same r (or_introl eq_refl)), IH; [reflexivity|].
  intros k Member. apply Same. now right.
Qed.
End Directory.

Print Assumptions small_view_has_no_page_dependency.
Print Assumptions large_view_cannot_choose_inline.
Print Assumptions complete_partition_recovers_its_exact_order.
Print Assumptions selected_view_refuses_a_missing_or_wrong_page.
Print Assumptions unselected_pages_do_not_change_predecessor.
Print Assumptions promote_and_recover_exact_rows.

Section OrderedWindows.
Context {Row : Type}.
Inductive tree := Leaf (rows : list Row) | Join (left right : tree).

Fixpoint rows t := match t with Leaf r => r | Join l r => rows l ++ rows r end.
Fixpoint count t := match t with Leaf r => length r | Join l r => count l + count r end.

Theorem count_is_logical_length t : count t = length (rows t).
Proof. induction t; simpl; [reflexivity|now rewrite length_app, IHt1, IHt2]. Qed.

Fixpoint drop_rank t offset :=
  match t with
  | Leaf r => skipn offset r
  | Join l r =>
      if offset <? count l then drop_rank l offset ++ rows r
      else drop_rank r (offset - count l)
  end.

Theorem drop_rank_has_exact_suffix t offset : drop_rank t offset = skipn offset (rows t).
Proof.
  revert offset. induction t as [r|l IHl r IHr]; intros offset; simpl; [reflexivity|].
  rewrite count_is_logical_length, skipn_app.
  destruct (offset <? length (rows l)) eqn:Bound.
  - apply Nat.ltb_lt in Bound. rewrite IHl.
    replace (offset - length (rows l)) with 0 by (symmetry; apply Nat.sub_0_le; now apply Nat.lt_le_incl).
    reflexivity.
  - apply Nat.ltb_ge in Bound. rewrite IHr, (skipn_all2 (rows l) Bound). reflexivity.
Qed.

Theorem bounded_window_has_exact_ranks t offset limit :
  firstn limit (drop_rank t offset) = firstn limit (skipn offset (rows t)).
Proof. now rewrite drop_rank_has_exact_suffix. Qed.

Theorem rotate_preserves_exact_view a b c :
  rows (Join (Join a b) c) = rows (Join a (Join b c)).
Proof. simpl. symmetry. apply app_assoc. Qed.
(* Splitting an over-budget leaf keeps exact order and rank. Rotating a
   new spine does not change retained subtree rows or their bindings. *)
Theorem leaf_split_has_exact_rows_and_count entries cut :
  let t := Join (Leaf (firstn cut entries)) (Leaf (skipn cut entries)) in
  rows t = entries /\ count t = length entries.
Proof.
  simpl. assert (E := firstn_skipn cut entries). split; [exact E|].
  rewrite <- length_app. now rewrite E.
Qed.

Theorem double_rotation_preserves_order a b c d :
  rows (Join (Join a (Join b c)) d) = rows (Join (Join a b) (Join c d)).
Proof. simpl. repeat rewrite <- app_assoc. reflexivity. Qed.
End OrderedWindows.

Print Assumptions count_is_logical_length.
Print Assumptions bounded_window_has_exact_ranks.
Print Assumptions rotate_preserves_exact_view.

Print Assumptions leaf_split_has_exact_rows_and_count.
Print Assumptions double_rotation_preserves_order.
