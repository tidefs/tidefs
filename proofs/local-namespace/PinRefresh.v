(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List.
Import ListNotations.

Inductive publication := Returned | Failed.
Inductive pin_edit := KeepData | InstallData.
Definition select_edit (same_root : bool) := if same_root then InstallData else KeepData.
Section Refresh.
Context {Serial Inode Data Root : Type}.
Variable eq_serial : forall x y : Serial, {x=y}+{x<>y}.
Variable eq_inode : forall x y : Inode, {x=y}+{x<>y}.
Variable eq_root : forall x y : Root, {x=y}+{x<>y}.
Variable root : Data -> Root.
(* Full placements carry the member, dataset and inode object. Equality of
   file bytes (or just their hash) is NOT this comparison. *)
Variable owner : Root -> Inode.
Record binding := Pin { serial : Serial; inode : Inode; data : Data }.
Definition agrees (versions : Inode -> Data) row :=
  owner (root (data row)) = inode row /\ data row = versions (inode row).
(* versions retains the last value of a detached inode as ghost state. The
   implementation need not keep its durable table row or a name for it. *)
Definition edit_versions result versions i (fresh : Data) q := match result with
  | Failed => versions q | Returned => if eq_inode q i then fresh else versions q end.
Definition update_one old fresh row :=
  match select_edit (if eq_root (root (data row)) old then true else false) with
  | InstallData => Pin (serial row) (inode row) fresh | KeepData => row end.
Definition edited result old fresh rows := match result with
  | Returned => map (update_one old fresh) rows | Failed => rows end.

Lemma predecessor_exact versions row i : agrees versions row -> owner (root (versions i)) = i ->
  (root (data row) = root (versions i) <-> inode row = i).
Proof. intros [Own V] Target; split; [congruence|intro E; rewrite V,E; reflexivity]. Qed.
Lemma edit_one_exact result versions row i fresh : agrees versions row -> owner (root (versions i)) = i ->
  let after := match result with Failed => row | Returned => update_one (root (versions i)) fresh row end in
  serial after = serial row /\ inode after = inode row /\
  data after = edit_versions result versions i fresh (inode row).
Proof.
  intros A Target. pose proof (predecessor_exact _ _ _ A Target) as Exact.
  destruct A as [Own V]. destruct result; cbn [update_one edit_versions].
  - cbv zeta; unfold update_one,edit_versions. destruct (eq_root (root (data row)) (root (versions i))), (eq_inode (inode row) i); cbn [select_edit serial inode data]; intuition congruence.
  - auto.
Qed.
Theorem refresh_preserves result versions rows i fresh : Forall (agrees versions) rows ->
  owner (root (versions i)) = i -> owner (root fresh) = i ->
  Forall (agrees (edit_versions result versions i fresh)) (edited result (root (versions i)) fresh rows).
Proof.
  intros A Target New. induction A as [|r rest R Tail IH]; destruct result; cbn [edited map] in *;
    try constructor; auto.
  pose proof (edit_one_exact Returned _ _ _ fresh R Target) as [_ [I D]].
  cbv zeta in I,D. unfold agrees. rewrite I,D. unfold edit_versions.
  destruct (eq_inode (inode r) i); [split; congruence|]. destruct R as [O V]; split; congruence.
Qed.

Fixpoint inspect h rows := match rows with [] => None | r::rest =>
  if eq_serial h (serial r) then Some r else inspect h rest end.
Theorem refresh_lookup result old fresh rows h : inspect h (edited result old fresh rows) =
  match result with Failed => inspect h rows | Returned => option_map (update_one old fresh) (inspect h rows) end.
Proof.
  destruct result; [|reflexivity]. induction rows as [|r rest IH]; [reflexivity|].
  cbn [edited map inspect] in *. assert (S : serial (update_one old fresh r) = serial r).
  { unfold update_one; destruct (eq_root _ _); reflexivity. }
  rewrite S. destruct (eq_serial h (serial r)); cbn; auto.
Qed.
Lemma inspect_agrees versions rows h r : Forall (agrees versions) rows -> inspect h rows = Some r -> agrees versions r.
Proof. intro H. induction H as [|x xs X Xs IH]; cbn [inspect]; [discriminate|].
  destruct (eq_serial _ _); [intro E; injection E as E; subst; assumption|exact IH]. Qed.
Theorem open_observation result versions rows i fresh h r : Forall (agrees versions) rows ->
  owner (root (versions i)) = i -> inspect h rows = Some r ->
  option_map data (inspect h (edited result (root (versions i)) fresh rows)) =
    Some (edit_versions result versions i fresh (inode r)).
Proof.
  intros A Target H. pose proof (inspect_agrees _ _ _ _ A H) as R.
  pose proof (edit_one_exact result _ _ _ fresh R Target) as [_ [_ D]].
  rewrite refresh_lookup. destruct result; rewrite H; cbn in *; congruence.
Qed.
End Refresh.

(* The adapter may return any success token. Only the owner's completed
   receipt, not the result of writing a label, selects the refresh branch. *)
Definition outcome_of {H} (report:option H) := match report with Some _=>Returned|None=>Failed end.
Section Receipt.
Context {S I D R H:Type} (es:forall a b:S,{a=b}+{a<>b}) (ei:forall a b:I,{a=b}+{a<>b}) (er:forall a b:R,{a=b}+{a<>b}) (root:D->R) (owner:R->I).
Variables (versions:I->D) (i:I) (fresh:D) (rows:list(@binding S I D)).
Definition after_report (report:option H) := edited er root (outcome_of report) (root(versions i)) fresh rows.
Lemma refusal_preserves_rows : after_report None=rows. Proof. reflexivity. Qed.
Theorem serial_after_report report h row : Forall (agrees root owner versions) rows -> owner(root(versions i))=i -> inspect es h rows=Some row ->
 option_map data (inspect es h (after_report report))=Some(match report with None=>versions(inode row)|Some _=>if ei (inode row) i then fresh else versions(inode row) end).
Proof. intros A K E;unfold after_report;rewrite (open_observation es ei er root owner _ _ _ _ _ _ _ A K E);destruct report;reflexivity. Qed.
End Receipt.
