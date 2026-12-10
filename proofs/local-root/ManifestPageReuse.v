From Stdlib Require Import List Arith Bool.
Import ListNotations.

(* Pages are exact byte strings in one dataset key space. The writer may
   choose any bounded partition of the logical bytes. Key equality denotes
   the same durable immutable page. The receipt-backed predecessor is the
   only source of old bodies for staging; new keys must be vacant. *)
Definition body := list nat.
Definition store := nat -> option body.
Definition exact := list (nat * body).
Definition has (s : store) (p : nat * body) := s (fst p) = Some (snd p).

Fixpoint read_pages (s : store) (keys : list nat) : option body :=
  match keys with
  | [] => Some []
  | k :: ks =>
      match s k, read_pages s ks with
      | Some bytes, Some tail => Some (bytes ++ tail)
      | _, _ => None
      end
  end.

Theorem ordered_pages_reconstruct_exact_bytes s pages :
  Forall (has s) pages ->
  read_pages s (map fst pages) = Some (concat (map snd pages)).
Proof.
  intro H. induction H as [|[key bytes] rows Hit _ IH]; simpl; auto.
  unfold has in Hit. simpl in Hit. now rewrite Hit, IH.
Qed.

Definition select (pending prior : store) : store := fun key =>
  match pending key with Some bytes => Some bytes | None => prior key end.

Theorem staged_read_matches_sealed_read before pending prior after pages :
  (forall k, pending k <> None -> before k = None) ->
  (forall k b, prior k = Some b -> before k = Some b) ->
  (forall k b, pending k = Some b -> after k = Some b) ->
  (forall k b, pending k = None -> before k = Some b -> after k = Some b) ->
  Forall (has (select pending prior)) pages ->
  read_pages after (map fst pages) = Some (concat (map snd pages)).
Proof.
  intros Vac Prior Append Keep H. apply ordered_pages_reconstruct_exact_bytes.
  eapply Forall_impl; [|exact H]. intros [k b] Hit.
  unfold has, select in *. simpl in *. destruct (pending k) as [v|] eqn:E.
  - inversion Hit; subst. now apply Append.
  - now apply Keep, Prior.
Qed.

Theorem no_fallback_to_unselected_pages pending prior key rest :
  pending key = None -> prior key = None -> read_pages (select pending prior) (key :: rest) = None.
Proof. intros P R. simpl. unfold select. now rewrite P, R. Qed.

(* Dropped keys are debt, not immediate deletion authority. The selected
   predecessor (if publication fails), successor, and snapshot roots each
   contribute every page, even one first written by an older root. *)
Definition reclaimable (obsolete protected : list nat) k :=
  In k obsolete /\ ~ In k protected.

Theorem any_selected_root_protects_its_pages obsolete prefix root suffix key :
  In key root -> ~ reclaimable obsolete (prefix ++ root ++ suffix) key.
Proof.
  intros InRoot [_ NotProtected]. apply NotProtected.
  apply in_or_app; right. apply in_or_app; now left.
Qed.

Print Assumptions ordered_pages_reconstruct_exact_bytes.
Print Assumptions staged_read_matches_sealed_read.
Print Assumptions no_fallback_to_unselected_pages.
Print Assumptions any_selected_root_protects_its_pages.

(* Publication owns the exact logical bytes from which it computed the
   signed commitment. Compare selected page bodies against that sequence,
   without first allocating the concatenation. The page reader still
   checks bounds and the order in the marker. MAC/digest collision
   resistance, Rust byte ranges and the immutable Pool seal are trusted. *)
Definition body_eq := list_eq_dec Nat.eq_dec.

Fixpoint matches_pages (pages : list body) (expected : body) : bool :=
  match pages with
  | [] => if body_eq expected [] then true else false
  | page :: rest =>
      if body_eq page (firstn (length page) expected)
      then matches_pages rest (skipn (length page) expected)
      else false
  end.

Theorem staged_page_comparison_exact pages expected :
  matches_pages pages expected = true <-> concat pages = expected.
Proof.
  revert expected. induction pages as [|page rest IH]; intros expected; simpl.
  - destruct (body_eq expected []) as [->|H]; split; congruence.
  - destruct (body_eq page (firstn (length page) expected)) as [H|H].
    + rewrite IH. split.
      * intro E. rewrite H, E. apply firstn_skipn.
      * intro E. rewrite <- E. now rewrite skipn_app, Nat.sub_diag, skipn_all.
    + split; [discriminate|]. intro E. exfalso. apply H.
      rewrite <- E, firstn_app, Nat.sub_diag, firstn_all. now rewrite app_nil_r.
Qed.
Print Assumptions staged_page_comparison_exact.
