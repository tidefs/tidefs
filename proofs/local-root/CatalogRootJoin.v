(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Sorting.Permutation.
Import ListNotations.

(* IDs stand for whole stable identities. Kinds stand for the exact tags.
   The ordered index contains only the ID and kind copied from each row;
   sorting permutes those pairs. The typed-root table has unique keys. *)
Definition catalog := list (nat * nat).
Record root := { key : nat; claimed : nat; kind : nat }.
Definition ids (rows : catalog) := map fst rows.
Definition keys (roots : list root) := map key roots.
Definition exact_binding (rows : catalog) (r : root) : Prop :=
  key r = claimed r /\ In (key r, kind r) rows.
Definition complete rows roots :=
  NoDup (ids rows) /\ Forall (exact_binding rows) roots /\
  incl (ids rows) (keys roots).

Lemma exact_bindings_cover_keys rows roots :
  Forall (exact_binding rows) roots -> incl (keys roots) (ids rows).
Proof.
  intros H id Hit. apply in_map_iff in Hit as [r [<- InRoot]].
  apply Forall_forall with (x:=r) in H; [|exact InRoot].
  apply in_map_iff. exists (key r, kind r). destruct H; auto.
Qed.

Lemma permuted_identity_and_kind rows index :
  Permutation rows index -> forall r,
  exact_binding rows r <-> exact_binding index r.
Proof.
  intros P r. unfold exact_binding. split; intros [E H]; split; auto.
  - eapply Permutation_in; [exact P|exact H].
  - eapply Permutation_in; [apply Permutation_sym; exact P|exact H].
Qed.

(* The final count can replace a second lookup for every catalog entry.
   It is sound only after checking uniqueness and every typed-root row. *)
Theorem complete_join_exact rows index roots :
  Permutation rows index -> NoDup (keys roots) ->
  (NoDup (ids index) /\ Forall (exact_binding index) roots /\
   length index = length roots) <-> complete rows roots.
Proof.
  intros P R. pose proof (Permutation_map fst P) as I.
  pose proof (Permutation_length P) as L. unfold complete.
  assert (F : Forall (exact_binding index) roots <-> Forall (exact_binding rows) roots).
  { repeat rewrite Forall_forall. split; intros H r Hr; specialize (H r Hr).
    - apply (proj2 (permuted_identity_and_kind rows index P r)); assumption.
    - apply (proj1 (permuted_identity_and_kind rows index P r)); assumption. }
  rewrite F. rewrite <- L. split.
  - intros [N [B E]]. split.
    + exact (Permutation_NoDup (Permutation_sym I) N).
    + split; [exact B|]. apply NoDup_length_incl; [exact R| |now apply exact_bindings_cover_keys].
      unfold ids, keys. now rewrite !length_map, E.
  - intros [N [B C]]. split.
    + exact (Permutation_NoDup I N).
    + split; [exact B|]. apply Nat.le_antisymm.
      * pose proof (NoDup_incl_length N C) as S. unfold ids, keys in S. now rewrite !length_map in S.
      * pose proof (NoDup_incl_length R (exact_bindings_cover_keys _ _ B)) as S.
        unfold ids, keys in S. now rewrite !length_map in S.
Qed.

(* A duplicate can otherwise replace a missing identity and keep the count. *)
Example duplicate_cannot_cover_orphan :
  ~ complete [(1, 0); (1, 0)]
      [{| key:=1; claimed:=1; kind:=0 |}; {| key:=2; claimed:=2; kind:=0 |}].
Proof.
  intros [N _]. change (NoDup [1; 1]) in N.
  inversion N as [|x tail notin rest]; subst. apply notin. now left.
Qed.

Print Assumptions complete_join_exact.
Print Assumptions duplicate_cannot_cover_orphan.

Module Ancestry.
(* A borrowed slot denotes the whole selected row. Metadata stands for
   the exact path and type information used by the edge check. *)
Record row := Row { number : nat; metadata : nat; parent : option nat }.
Definition lookup (rows : list row) id :=
  find (fun r => Nat.eqb (number r) id) rows.

Lemma lookup_present rows r :
  NoDup (map number rows) -> In r rows -> lookup rows (number r) = Some r.
Proof.
  unfold lookup. induction rows as [|a rows IH]; [contradiction|].
  intros Unique [E|InTail]; cbn.
  - subst. now rewrite Nat.eqb_refl.
  - inversion Unique as [|? ? Fresh Rest]; subst.
    destruct (Nat.eqb_spec (number a) (number r)) as [E|E].
    + exfalso. apply Fresh. rewrite E. now apply in_map.
    + now apply IH.
Qed.

Lemma lookup_preserved rows index id :
  NoDup (map number rows) -> Permutation rows index ->
  lookup rows id = lookup index id.
Proof.
  intros N P. destruct (lookup rows id) as [r|] eqn:H.
  - apply find_some in H as [I E]. apply Nat.eqb_eq in E. subst id.
    symmetry. apply lookup_present.
    + exact (Permutation_NoDup (Permutation_map number P) N).
    + exact (Permutation_in _ P I).
  - destruct (lookup index id) as [r|] eqn:G; [|reflexivity].
    apply find_some in G as [I E]. apply Nat.eqb_eq in E. subst id.
    rewrite (lookup_present rows r N (Permutation_in _ (Permutation_sym P) I)) in H.
    discriminate.
Qed.

(* Record the ordered hash input and the first error, not just validity.
   The initial ID is hashed but is NOT a previously followed parent.
   Budget exhaustion is never a successful end of chain. *)
Inductive trace :=
| Hash (id : nat) (rest : trace)
| Done | Limit | Duplicate | Cycle | Missing | WrongPath.

Section Walk.
Variable allowed : row -> row -> bool.
Fixpoint walk {A : Type} (get : nat -> option row) (seen : A -> nat -> bool)
    (mark : nat -> A -> A) (fuel : nat) (child : row) (last : option nat)
    (state : A) : trace :=
  match fuel with
  | 0 => Limit
  | S k =>
    match parent child with
    | None => Done
    | Some id =>
      if match last with Some prev => Nat.eqb id prev | None => false end
      then Duplicate else if seen state id then Cycle else
      match get id with
      | None => Missing
      | Some r => if allowed child r
                  then Hash id (walk get seen mark k r (Some id) (mark id state))
                  else WrongPath
      end
    end
  end.

Definition visited (past : list nat) id := existsb (Nat.eqb id) past.
Definition marked turn (slots : nat -> nat) id := Nat.eqb (slots id) turn.
Definition write turn id (slots : nat -> nat) x :=
  if Nat.eqb x id then turn else slots x.

Lemma walk_exact rows index turn fuel :
  NoDup (map number rows) -> Permutation rows index ->
  forall child last past slots,
    (forall x, visited past x = marked turn slots x) ->
    walk (lookup rows) visited cons fuel child last past =
    walk (lookup index) (marked turn) (write turn) fuel child last slots.
Proof.
  intros N P. induction fuel as [|k IH]; intros child last past slots M;
    cbn [walk]; [reflexivity|].
  destruct (parent child) as [id|]; [|reflexivity].
  rewrite (M id), (lookup_preserved rows index id N P).
  destruct (lookup index id) as [r|]; [|reflexivity].
  rewrite (IH r (Some id) (id :: past) (write turn id slots)); [reflexivity|].
  intro x. unfold visited, marked, write. cbn [existsb].
  destruct (Nat.eqb x id); [now rewrite Nat.eqb_refl|exact (M x)].
Qed.

Theorem fresh_walk rows index turn slots fuel start :
  NoDup (map number rows) -> Permutation rows index ->
  (forall x, slots x <> turn) ->
  Hash (number start) (walk (lookup rows) visited cons fuel start None []) =
  Hash (number start) (walk (lookup index) (marked turn) (write turn) fuel start None slots).
Proof.
  intros N P Fresh. f_equal. apply walk_exact; try assumption.
  intro x. symmetry. now apply Nat.eqb_neq.
Qed.

Fixpoint exhausted t : Prop :=
  match t with Limit => True | Hash _ tail => exhausted tail | _ => False end.

(* Every successful step adds a previously unseen catalog ID. Reserve
   one more inspection for the final test, including on malformed input. *)
Lemma scan_bound rows fuel child last past :
  NoDup past -> incl past (map number rows) -> length rows < length past + fuel ->
  ~ exhausted (walk (lookup rows) visited cons fuel child last past).
Proof.
  revert child last past. induction fuel as [|k IH]; intros child last past N I B.
  - pose proof (NoDup_incl_length N I) as L. rewrite length_map in L.
    rewrite Nat.add_0_r in B. apply Nat.lt_nge in B. contradiction.
  - cbn [walk]. destruct (parent child) as [id|]; [|easy].
    destruct (match last with Some prev => Nat.eqb id prev | None => false end);
      [easy|].
    destruct (visited past id) eqn:V; [easy|].
    destruct (lookup rows id) as [r|] eqn:H; [|easy].
    destruct (allowed child r); [|easy].
    apply IH.
    + constructor; [|exact N]. intro Hit.
      assert (visited past id = true) by
        (apply existsb_exists; exists id; split; [exact Hit|apply Nat.eqb_refl]).
      congruence.
    + apply incl_cons; [|exact I]. apply find_some in H as [Hit E].
      apply Nat.eqb_eq in E. rewrite <- E. now apply in_map.
    + rewrite Nat.add_succ_r in B. exact B.
Qed.

Theorem enough_steps rows index turn slots start :
  NoDup (map number rows) -> Permutation rows index ->
  (forall x, slots x <> turn) ->
  ~ exhausted (Hash (number start) (walk (lookup index) (marked turn) (write turn)
                         (S (length rows)) start None slots)).
Proof.
  intros N P Fresh. rewrite <- (fresh_walk rows index turn slots _ start N P Fresh).
  apply scan_bound; [constructor|apply incl_nil_l|apply Nat.lt_succ_diag_r].
Qed.
End Walk.

(* Two clones can share a snapshot. Reusing the first walk number without
   clearing its mark falsely reports a cycle in the second clone. *)
Example shared_snapshot :
  let check := fun n => walk (fun _ _ => true) (lookup [Row 7 0 None])
      (marked n) (write n) 2 (Row 9 0 (Some 7)) None (write 1 7 (fun _ => 0)) in
  check 1 = Cycle /\ check 2 = Hash 7 Done.
Proof. split; reflexivity. Qed.

Print Assumptions fresh_walk.
Print Assumptions enough_steps.
Print Assumptions shared_snapshot.
End Ancestry.

(* Fixed bytes and the identity projection belong to one immutable input.
   A fork can share them, but an edit detaches before changing its rows.
   Neither cached result supplies a decision about a new root table. *)
Section Projection.
Context {byte : Type}.
Variable serialize : catalog -> list byte.
Definition image (rows : catalog) := (rows, serialize rows).
Definition use_image (same : bool) (old current : catalog) :=
  if same then image old else image current.

Theorem projection_is_exact same old current :
  (same = true -> old = current) -> use_image same old current = image current.
Proof. destruct same; cbn; auto. intros H. now rewrite (H eq_refl). Qed.

Theorem each_new_table_still_requires_a_complete_join same old current roots :
  (same = true -> old = current) -> NoDup (keys roots) ->
  let index := fst (use_image same old current) in
  (NoDup (ids index) /\ Forall (exact_binding index) roots /\
   length index = length roots) <-> complete current roots.
Proof.
  intros Same Unique. rewrite (projection_is_exact same old current Same).
  cbn [image]. apply complete_join_exact; [apply Permutation_refl|assumption].
Qed.

(* The generation, live reference values and exact frontiers are issued
   only once. The preview needs widths, never provisional encoded values. *)
Fixpoint fixed_rows (rows : list (list byte)) :=
  match rows with [] => [] | row :: rest => row ++ fixed_rows rest end.

Lemma equal_width_rows n rows :
  Forall (fun row => length row = n) rows ->
  length (fixed_rows rows) = length rows * n.
Proof.
  intros H. induction H as [|r rows Width Rest IH]; cbn; [reflexivity|].
  now rewrite app_length, Width, IH.
Qed.

Theorem quoted_sections_cover_exact_transcript (header catalog_bytes props trailer : list byte)
    (datasets cursors members indexes : list (list byte)) :
  Forall (fun row => length row = 97) datasets ->
  Forall (fun row => length row = 80) cursors ->
  Forall (fun row => length row = 24) members ->
  Forall (fun row => length row = 48) indexes ->
  length (header ++ catalog_bytes ++ props ++ fixed_rows datasets ++
          fixed_rows cursors ++ fixed_rows members ++ fixed_rows indexes ++ trailer) =
  length header + length catalog_bytes + length props + length datasets * 97 +
  length cursors * 80 + length members * 24 + length indexes * 48 + length trailer.
Proof.
  intros D C M I. rewrite !app_length, (equal_width_rows _ _ D),
    (equal_width_rows _ _ C), (equal_width_rows _ _ M), (equal_width_rows _ _ I).
  now rewrite !Nat.add_assoc.
Qed.
End Projection.
Print Assumptions projection_is_exact.
Print Assumptions each_new_table_still_requires_a_complete_join.
Print Assumptions quoted_sections_cover_exact_transcript.

(* A candidate over the same checked catalog and immutable key set needs
   only the replacements checked. Membership changes use complete_join_exact
   instead; equal table size does not establish this premise. *)
Module SelectedRows.
Definition apply_row (lookup : nat -> option root) (old : root) : root :=
  match lookup (key old) with Some r => r | None => old end.
Theorem checked_overlay rows base lookup :
  complete rows base ->
  (forall id r, lookup id = Some r -> key r = id /\ exact_binding rows r) ->
  complete rows (map (apply_row lookup) base) /\
  keys (map (apply_row lookup) base) = keys base.
Proof.
  intros (N & A & I) E.
  assert (K : keys (map (apply_row lookup) base) = keys base).
  { unfold keys. rewrite map_map. apply map_ext. intro r. unfold apply_row.
    destruct (lookup (key r)) eqn:L. now apply (proj1 (E _ _ L)). reflexivity. }
  split; [|exact K]. unfold complete. rewrite K. split; [exact N|].
  split; [|exact I]. rewrite Forall_forall in A |- *.
  intros r H. apply in_map_iff in H as (x & <- & X). unfold apply_row.
  destruct (lookup (key x)) eqn:L; [exact (proj2 (E _ _ L))|exact (A _ X)].
Qed.
Print Assumptions checked_overlay.
End SelectedRows.

(* Side obligations are keyed by identity, not catalog name or position.
   A replacement cannot change the type of a surviving selected owner. *)
Module FileBindings.
Definition retained (base next : nat -> option nat) :=
  forall id a b, base id = Some a -> next id = Some b -> a = b.
Theorem unchanged_kind (base next : nat -> option nat) id k :
  retained base next -> base id = Some k -> next id <> None -> next id = Some k.
Proof.
  intros R B N. destruct (next id) as [kind|] eqn:E; [|contradiction].
  now rewrite (R id k kind B E).
Qed.
Print Assumptions unchanged_kind.
End FileBindings.
