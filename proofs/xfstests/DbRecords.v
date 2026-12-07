(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.
Section Database.
  Context {A : Type}.
  Definition database := list (nat * A).
  Fixpoint fetch (key : nat) (d : database) := match d with
    | [] => None | (k,v)::rest => if key =? k then Some v else fetch key rest end.
  Definition insert (key : nat) (v : A) d :=
    match fetch key d with None => (true,(key,v)::d) | Some _ => (false,d) end.
  Lemma fetch_absent k d : fetch k d = None <-> ~In k (map fst d).
  Proof. induction d as [|[q v] d IH]; cbn; [tauto|]. destruct (Nat.eqb_spec k q); intuition congruence. Qed.
  Theorem first_value_wins k v d : fetch k (snd (insert k v d)) =
    match fetch k d with None => Some v | previous => previous end.
  Proof. unfold insert. destruct (fetch k d) eqn:E; cbn; [exact E|now rewrite Nat.eqb_refl]. Qed.
  Theorem other_key k q v d : k <> q -> fetch q (snd (insert k v d)) = fetch q d.
  Proof. intro N. unfold insert. destruct (fetch k d); cbn; [reflexivity|]. destruct (Nat.eqb_spec q k); congruence. Qed.
  Theorem insert_unique k v d : NoDup (map fst d) -> NoDup (map fst (snd (insert k v d))).
  Proof. intro H. unfold insert. destruct (fetch k d) eqn:E; cbn; auto. constructor; [now apply fetch_absent|auto]. Qed.
  Fixpoint load (d : database) (rows : list (nat*A)) := match rows with
    | [] => d | (k,v)::rest => load (snd (insert k v d)) rest end.
  Theorem first_across_load k rows d : fetch k (load d rows) =
    match fetch k d with Some v => Some v | None => fetch k rows end.
  Proof.
    revert d; induction rows as [|[q v] rest IH]; intro d; cbn [load fetch].
    - now destruct (fetch k d).
    - rewrite IH. destruct (Nat.eqb_spec k q) as [->|N].
      + rewrite first_value_wins; now destruct (fetch q d).
      + rewrite other_key by congruence. now destruct (fetch k d).
  Qed.
  Lemma load_bound rows d : length (load d rows) <= length d + length rows.
  Proof.
    revert d; induction rows as [|[q v] rest IH]; intro d; cbn [load length]; [lia|].
    specialize (IH (snd (insert q v d))). unfold insert in *.
    destruct (fetch q d); cbn [snd length] in *; lia.
  Qed.
  Definition order (d : database) := rev (map fst d).
  Definition slot (keys : list nat) i := nth_error keys (i mod length keys).
  Theorem sequential_covers d k v : fetch k d = Some v -> exists i,
    i < length d /\ slot (order d) i = Some k.
  Proof.
    intro E. assert (I : In k (order d)). { unfold order. apply (proj1 (in_rev _ _)).
      destruct (in_dec Nat.eq_dec k (map fst d)) as [Y|N]; [exact Y|]. apply (proj2 (fetch_absent _ _)) in N; congruence. }
    apply In_nth_error in I as [i N]. assert (L : i < length (order d)).
    { apply nth_error_Some; congruence. } exists i. split.
    - unfold order in L. now rewrite length_rev, length_map in L.
    - unfold slot. now rewrite Nat.mod_small.
  Qed.
  Definition read_ok (eq : A -> A -> bool) d k observed := match fetch k d, observed with
    | Some a, Some b => eq a b | _,_ => false end.
  Theorem read_exact eq (eq_exact : forall a b, eq a b = true <-> a=b) d k observed :
    read_ok eq d k observed = true <-> exists v, fetch k d = Some v /\ observed = Some v.
  Proof. unfold read_ok. destruct (fetch k d), observed; try rewrite eq_exact; split;
    try (intros [v [M N]]; congruence); try discriminate. intros ->; eauto. Qed.
End Database.
