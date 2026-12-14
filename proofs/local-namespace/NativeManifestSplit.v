(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* Fixed slot credits, not a byte layout. Only newly built pages are
   charged. The retained constructor holds a checked, immutable reference;
   its rows describe the cold meaning and are not fetched by [stage]. *)
Inductive node := Row (binding : nat)
                | Retained (reference : nat) (cold_rows : list nat)
                | Page (children : list node).

Inductive atom := Binding (value : nat) | Sealed (ref : nat) (cold_rows : list nat).
Fixpoint atoms n : list atom :=
  match n with
  | Row x => [Binding x]
  | Retained r xs => [Sealed r xs]
  | Page cs => (fix children_rows ch := match ch with
                | [] => []
                | head :: tail => atoms head ++ children_rows tail
                end) cs
  end.

Lemma page_atoms cs : atoms (Page cs) = flat_map atoms cs.
Proof. reflexivity. Qed.

(* A level emits at most two nonempty pages. Split near the middle
   when one additional slot overflows the level. *)
Inductive parts := One (a : list node) | Two (a b : list node).
Definition repack cap xs :=
  if length xs <=? cap then One xs
  else let k := Nat.div2 (length xs) in Two (firstn k xs) (skipn k xs).
Definition children p := match p with One a => a | Two a b => a ++ b end.
Definition pages p := match p with One a => [Page a] | Two a b => [Page a; Page b] end.
Definition promote p := match p with One a => Page a | Two a b => Page [Page a; Page b] end.
Definition weight p := length (pages p).

Lemma repack_child_order cap xs : children (repack cap xs) = xs.
Proof. unfold repack; destruct (length xs <=? cap); [reflexivity|apply firstn_skipn]. Qed.

Definition fits cap (xs : list node) := 0 < length xs <= cap.
Definition packed cap p := match p with One a => fits cap a | Two a b => fits cap a /\ fits cap b end.

Lemma repack_capacity_two cap xs :
  2 <= cap -> 0 < length xs <= cap + 2 -> packed cap (repack cap xs).
Proof.
  intros Cap N. unfold repack. destruct (length xs <=? cap) eqn:E.
  - apply Nat.leb_le in E. unfold packed, fits; lia.
  - apply Nat.leb_gt in E.
    pose proof (Nat.lt_div2 (length xs)) as D.
    pose proof (Nat.div2_odd (length xs)) as Half.
    assert (0 < Nat.div2 (length xs)) as P.
    { destruct xs as [|a [|b rest]]; cbn [length] in E; try lia.
      change (0 < S (Nat.div2 (length rest))). apply Nat.lt_0_succ. }
    unfold packed, fits. rewrite length_firstn, length_skipn.
    rewrite Nat.min_l by lia.
    destruct (Nat.odd (length xs)); cbn [Nat.b2n] in Half; lia.
Qed.

Lemma repack_capacity cap xs :
  2 <= cap -> 0 < length xs <= S cap -> packed cap (repack cap xs).
Proof. intros Cap N. apply repack_capacity_two; lia. Qed.

Lemma pages_atoms p : flat_map atoms (pages p) = flat_map atoms (children p).
Proof. destruct p; cbn [pages children flat_map]; rewrite !page_atoms, ?flat_map_app, !app_nil_r; reflexivity. Qed.
Lemma promoted_atoms p : atoms (promote p) = flat_map atoms (children p).
Proof.
  destruct p; cbn [promote children]; rewrite !page_atoms;
    [reflexivity|rewrite flat_map_app; cbn [flat_map]; now rewrite !page_atoms, app_nil_r].
Qed.

(* The path is leaf-parent first, root last. Each frame omits exactly the
   old child. Frame decoding and reference authentication happen outside
   this model. Replace just that child, preserving every sibling reference. *)
Definition frame := (list node * list node)%type.
Definition within cap (f : frame) := length (fst f) + 1 + length (snd f) <= cap.
Definition join (f : frame) p := fst f ++ pages p ++ snd f.
Definition push cap f p := repack cap (join f p).

Lemma push_child_order cap f p : children (push cap f p) = fst f ++ pages p ++ snd f.
Proof. apply repack_child_order. Qed.
Lemma at_most_two p : 0 < weight p <= 2.
Proof. destruct p; unfold weight; simpl; lia. Qed.
Lemma push_capacity cap f p : 2 <= cap -> within cap f -> packed cap (push cap f p).
Proof.
  intros CAP W. apply repack_capacity; [assumption|].
  unfold within in W. unfold join. rewrite !length_app.
  pose proof (at_most_two p). unfold weight in *; lia.
Qed.

Fixpoint stage cap path p : parts * nat :=
  match path with
  | [] => (p, weight p + if weight p =? 2 then 1 else 0)
  | f :: rest => let '(result, count) := stage cap rest (push cap f p) in
                  (result, weight p + count)
  end.

Fixpoint cold_splice path inside :=
  match path with
  | [] => inside
  | (before, after) :: rest =>
      cold_splice rest (flat_map atoms before ++ inside ++ flat_map atoms after)
  end.

Lemma push_cold cap f p :
  flat_map atoms (children (push cap f p)) =
  flat_map atoms (fst f) ++ flat_map atoms (children p) ++ flat_map atoms (snd f).
Proof. rewrite push_child_order, !flat_map_app, pages_atoms; reflexivity. Qed.

Theorem staged_root_matches_cold cap path p :
  atoms (promote (fst (stage cap path p))) = cold_splice path (flat_map atoms (children p)).
Proof.
  revert p. induction path as [|[before after] rest IH]; intro p.
  - apply promoted_atoms.
  - cbn [stage cold_splice]. specialize (IH (push cap (before, after) p)).
    rewrite push_cold in IH. destruct (stage cap rest (push cap (before, after) p)); exact IH.
Qed.

Theorem staged_pages_bound cap path p : snd (stage cap path p) <= 2 * S (length path) + 1.
Proof.
  revert p. induction path as [|f rest IH]; intro p; pose proof (at_most_two p).
  - cbn [stage snd length]. destruct (weight p =? 2); lia.
  - specialize (IH (push cap f p)). cbn [stage length].
    destruct (stage cap rest (push cap f p)); simpl in *; lia.
Qed.

Theorem staged_top_fits cap path p :
  2 <= cap -> packed cap p -> Forall (within cap) path ->
  packed cap (fst (stage cap path p)).
Proof.
  intros Cap P W. revert p P. induction W as [|f rest W _ IH]; intros p P.
  - exact P.
  - cbn [stage]. specialize (IH _ (push_capacity cap f p Cap W)).
    destruct (stage cap rest (push cap f p)); exact IH.
Qed.

Theorem promoted_root_capacity cap path p :
  2 <= cap -> packed cap p -> Forall (within cap) path ->
  exists cs, promote (fst (stage cap path p)) = Page cs /\ fits cap cs.
Proof.
  intros Cap P W. pose proof (staged_top_fits cap path p Cap P W) as Fit.
  destruct (fst (stage cap path p)) as [a|a b]; cbn [promote packed] in *.
  - now exists a.
  - exists [Page a; Page b]. split; [reflexivity|]. unfold fits. simpl. lia.
Qed.

(* Atom equality preserves exact retained references even when distinct
   references happen to have identical cold directory contents. Cold
   comparison alone would not detect that substitution. *)
Definition unfold_atom a := match a with Binding x => [x] | Sealed _ xs => xs end.
Definition cold_rows xs := flat_map unfold_atom xs.

(* [new_leaf] is the output of the checked local insert, not a caller's
   dirty-page list. [path] contains its checked ancestor frames. *)
Theorem insert_and_split_matches_cold cap path new_leaf :
  atoms (promote (fst (stage cap path (repack cap new_leaf)))) =
  cold_splice path (flat_map atoms new_leaf).
Proof. rewrite staged_root_matches_cold, repack_child_order; reflexivity. Qed.

Corollary insert_and_split_matches_cold_rows cap path new_leaf :
  cold_rows (atoms (promote (fst (stage cap path (repack cap new_leaf))))) =
  cold_rows (cold_splice path (flat_map atoms new_leaf)).
Proof. now rewrite insert_and_split_matches_cold. Qed.

Theorem two_split_plans_funded h1 h2 cap p1 p2 :
  snd (stage cap h1 p1) + snd (stage cap h2 p2) <=
  (2 * S (length h1) + 1) + (2 * S (length h2) + 1).
Proof. pose proof (staged_pages_bound cap h1 p1); pose proof (staged_pages_bound cap h2 p2); lia. Qed.

(* Leaf and its full parent both split, creating a new root. Existing
   sibling references are carried in order, not visited or re-emitted. *)
Example split_full_leaf_and_root :
  let reserve := Retained 10 [1] in
  let path := [([reserve], [])] in
  let edit := repack 2 [Row 2; Row 3; Row 4] in
  stage 2 path edit = (Two [reserve] [Page [Row 2]; Page [Row 3; Row 4]], 5).
Proof. reflexivity. Qed.
