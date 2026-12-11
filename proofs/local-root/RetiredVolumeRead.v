(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.PeanoNat Strings.String.
Require Import DatasetSelection.
Import ListNotations.
Section Admission.
Context {Id F V:Type} (live:Id->option(row F V)) (retired:Id->bool).
Definition open_view id := if retired id then ([],Refuse Missing) else mount View (option_map for_volume (live id)).
Theorem exact_reader id v : open_view id=([ExposeReader],Allow v) <-> retired id=false /\ live id=Some(Volume v).
Proof. unfold open_view;destruct (retired id),(live id) as [[[] a|b]|];cbn;intuition congruence. Qed.
End Admission.
(* Pure read gate after pinning the verified tip, complete catalog bytes and
   decoded volume map. A hole still depends on both metadata observations. *)
Definition gate_with {A} (both:A->A->A) catalog map := both catalog map.
Inductive answer := Error | Hole | Data.
Definition read (tip catalog map mapped data:bool) :=
 if tip && gate_with andb catalog map then if mapped then if data then Data else Error else Hole else Error.
Theorem hole_exact t c m d ok : read t c m d ok=Hole <-> t=true /\ c=true /\ m=true /\ d=false.
Proof. destruct t,c,m,d,ok;cbn;intuition congruence. Qed.
Theorem data_exact t c m d ok : read t c m d ok=Data <-> t=true /\ c=true /\ m=true /\ d=true /\ ok=true.
Proof. destruct t,c,m,d,ok;cbn;intuition congruence. Qed.

(* Pin only the catalog used by a completed verification of the selected
   root. This is the expected value, not the next read's observation. *)
Definition pin_catalog {A} (selected verified : bool) (bytes : A) :=
  if selected && verified then Some bytes else None.

Theorem pinned_catalog_is_selected_verified {A} selected verified (bytes pinned : A) :
  pin_catalog selected verified bytes = Some pinned ->
  selected = true /\ verified = true /\ pinned = bytes.
Proof. destruct selected, verified; cbn; intuition congruence. Qed.

Theorem pinned_catalog_cannot_replace_fresh_observation {A}
    (same : A -> A -> bool) expected fresh tip map mapped data :
  same expected fresh = false ->
  read tip (same expected fresh) map mapped data = Error.
Proof. intro H. rewrite H. now destruct tip. Qed.

Print Assumptions pinned_catalog_is_selected_verified.
Print Assumptions pinned_catalog_cannot_replace_fresh_observation.
(* Acquisition is not acceptance. Use a combined observation only after
   checking its catalog and manifest sectors independently. Otherwise run
   the original exact reads; partial observations do not reach the gate. *)
Definition paired (complete catalog_auth manifest_auth : bool) (grouped exact : bool * bool) :=
  if complete && catalog_auth && manifest_auth then grouped else exact.
Theorem paired_equivalent complete ca ma grouped exact :
  (complete && ca && ma = true -> grouped = exact) ->
  paired complete ca ma grouped exact = exact.
Proof. unfold paired. destruct (complete && ca && ma); auto. Qed.
Theorem paired_binding_keeps_both_checks complete ca ma grouped exact :
  gate_with andb (fst (paired complete ca ma grouped exact)) (snd (paired complete ca ma grouped exact)) = true ->
  if complete && ca && ma then fst grouped = true /\ snd grouped = true
  else fst exact = true /\ snd exact = true.
Proof. unfold paired,gate_with. destruct (complete && ca && ma); apply andb_true_iff. Qed.
(* Compare fixed-width encoded rows without collecting the expected leaf.
   Every row still participates, including unrelated datasets. *)
Section CatalogRows.
Context {Byte : Type} (eq_byte : forall a b : Byte, {a = b} + {a <> b}).
Variable width : nat.
Fixpoint match_rows (rows : list (list Byte)) (payload : list Byte) :=
  match rows with
  | [] => match payload with [] => true | _ => false end
  | row :: rest =>
      if list_eq_dec eq_byte row (firstn width payload)
      then match_rows rest (skipn width payload) else false
  end.

Theorem rowwise_leaf_exact rows payload :
  Forall (fun row => List.length row = width) rows ->
  match_rows rows payload = true <-> payload = List.concat rows.
Proof.
  intro Fixed. revert payload. induction Fixed as [|r rs R RS IH]; intro payload.
  - destruct payload; cbn; intuition discriminate.
  - cbn. destruct (list_eq_dec eq_byte r (firstn width payload)) as [E | N].
    + rewrite IH. split.
      * intro Rest. rewrite <- (firstn_skipn width payload) at 1. now rewrite <- E, Rest.
      * intro Full. rewrite Full, <- R at 1. now rewrite skipn_app, skipn_all, Nat.sub_diag.
    + split; [discriminate|]. intro Full. exfalso. apply N.
      rewrite Full, <- R at 1. now rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r.
Qed.

(* Flat volume maps, like catalogs, compare the canonical header, length,
   and every fixed-width row before any lookup can return bytes or a hole. *)
Theorem flat_map_exact expected_header seen_header rows payload :
  Forall (fun row => List.length row = width) rows ->
  (if list_eq_dec eq_byte expected_header seen_header
   then match_rows rows payload else false) = true <->
    seen_header = expected_header /\ payload = List.concat rows.
Proof.
  intro Fixed. destruct (list_eq_dec eq_byte expected_header seen_header) as [E | N].
  - rewrite (rowwise_leaf_exact rows payload Fixed). intuition congruence.
  - intuition congruence.
Qed.

Corollary rowwise_catalog_exact rows payload :
  Forall (fun row => List.length row = width) rows ->
  match_rows rows payload = true <-> payload = List.concat rows.
Proof. apply rowwise_leaf_exact. Qed.
End CatalogRows.
Local Open Scope string_scope.
Definition code:=gate_with (fun a b=>a++" && "++b) "catalog_matches" "v.verify_map(reader, offset, end, manifest)?".
Set Printing Width 1000.
Redirect "volume-read-binding" Eval vm_compute in code.
