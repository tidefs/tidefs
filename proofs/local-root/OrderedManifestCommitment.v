(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List Arith Lia.
Import ListNotations.

(* A fixed prefix splits logical ranges, not object keys. Tip rows may be
   empty, including an unused range. Prefix propagation is explicit in the
   digest API. These functions model exact encoded records, not hash security,
   manifest-key uniqueness, live edit coverage, or the Pool selector. *)
Section Ordered.
Context {Row Digest : Type}.
Variable tip_digest : list bool -> list Row -> Digest.
Variable join_digest : list bool -> (nat * Digest) -> (nat * Digest) -> Digest.

Inductive tree := Tip (rows : list Row) | Join (left right : tree).

Definition tip p rows := (length rows, tip_digest p rows).
Definition join p (l r : nat * Digest) := (fst l + fst r, join_digest p l r).

Fixpoint summarize p t :=
  match t with
  | Tip rows => tip p rows
  | Join l r => join p (summarize (false :: p) l) (summarize (true :: p) r)
  end.

Fixpoint ordered_rows t :=
  match t with
  | Tip rows => rows
  | Join l r => ordered_rows l ++ ordered_rows r
  end.

Theorem summary_counts_exact_order p t :
  fst (summarize p t) = length (ordered_rows t).
Proof.
  revert p. induction t; intros p; simpl; [reflexivity|].
  now rewrite IHt1, IHt2, app_length.
Qed.

(* Only the selected, authenticated predecessor may supply the summaries
   for siblings. Each tuple names the opposite side and contains the exact
   summary at that prefix. No flattened row/offset is carried along the path. *)
Fixpoint observe p t path : option (list (bool * (nat * Digest))) :=
  match path, t with
  | [], Tip _ => Some []
  | false :: rest, Join l r =>
      option_map (cons (false, summarize (true :: p) r)) (observe (false :: p) l rest)
  | true :: rest, Join l r =>
      option_map (cons (true, summarize (false :: p) l)) (observe (true :: p) r rest)
  | _, _ => None
  end.

Fixpoint replace t path rows :=
  match path, t with
  | [], Tip _ => Some (Tip rows)
  | false :: rest, Join l r => option_map (fun next => Join next r) (replace l rest rows)
  | true :: rest, Join l r => option_map (Join l) (replace r rest rows)
  | _, _ => None
  end.

Fixpoint recompute p siblings rows :=
  match siblings with
  | [] => tip p rows
  | (false, r) :: tail => join p (recompute (false :: p) tail rows) r
  | (true, l) :: tail => join p l (recompute (true :: p) tail rows)
  end.

Theorem one_range_rebuild_matches_full p t path rows :
  option_map (fun siblings => recompute p siblings rows) (observe p t path) =
  option_map (summarize p) (replace t path rows).
Proof.
  revert p t. induction path as [|side rest IH]; intros p t.
  - destruct t; reflexivity.
  - destruct side, t as [old|l r]; simpl; try reflexivity.
    + specialize (IH (true :: p) r).
      destruct (observe (true :: p) r rest), (replace r rest rows); simpl in *;
        try discriminate; try reflexivity. now inversion IH.
    + specialize (IH (false :: p) l).
      destruct (observe (false :: p) l rest), (replace l rest rows); simpl in *;
        try discriminate; try reflexivity. now inversion IH.
Qed.

(* Strict observation is a separate premise, not a cheap lookup through the
   digest path. A late missing page is indistinguishable by this path alone. *)
Definition admit (exact_pages : list bool) p t path rows :=
  if forallb (fun b => b) exact_pages
  then option_map (fun siblings => recompute p siblings rows) (observe p t path)
  else None.

Theorem missing_selected_page_refuses before after p t path rows :
  admit (before ++ false :: after) p t path rows = None.
Proof. unfold admit. now rewrite forallb_app, andb_false_r. Qed.
End Ordered.

Print Assumptions summary_counts_exact_order.
Print Assumptions one_range_rebuild_matches_full.
Print Assumptions missing_selected_page_refuses.
