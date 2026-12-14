(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool List PeanoNat.
Import ListNotations.

(* The same byte limit admits the Pool label and its qualified selector.
   Syntax is checked separately; admission never truncates the selector. *)
Definition qualified_pool_name {Byte : Type} limit syntax_ok (name : list Byte) :=
  if syntax_ok && Nat.leb (length name) limit then Some name else None.

Theorem qualified_pool_name_admission_is_exact {Byte : Type} limit syntax_ok
    (name selected : list Byte) :
  qualified_pool_name limit syntax_ok name = Some selected <->
  syntax_ok = true /\ length name <= limit /\ selected = name.
Proof.
  unfold qualified_pool_name.
  destruct syntax_ok; cbn; [| intuition discriminate].
  destruct (Nat.leb (length name) limit) eqn:H.
  - apply Nat.leb_le in H. split.
    + intro E. split; [reflexivity|]. split; [exact H|congruence].
    + intros [_ [_ ->]]. reflexivity.
  - split; [discriminate|].
    intros [_ [Fits _]]. apply Nat.leb_le in Fits. congruence.
Qed.

Print Assumptions qualified_pool_name_admission_is_exact.

(* The caller has already selected one of the two supported mount modes. *)
Inductive mode := View | Edit.

(* The recovered catalog maps exact dataset IDs to entries. A filesystem
   carries its root object and whether on-media inode 1 collides with FUSE's
   synthetic root. Neither reachability nor disk decoding is assumed proved
   by this selection theorem. No fallback to a different ID or older root. *)
Inductive problem := Missing | OtherKind | RootCollision.
(* Input to the common gate: absent, the wrong kind, or a candidate. Only
   a filesystem mount can encounter a reserved root inode. *)
Inductive entry (A:Type) := Other | Candidate (root_collision:bool) (object:A).
Arguments Other {A}. Arguments Candidate {A}.
Inductive result (A:Type) := Refuse (p:problem) | Allow (v:A).
Arguments Refuse {A}. Arguments Allow {A}.
Definition select {A} (e:option (entry A)) : result A := match e with
| None=>Refuse Missing | Some Other=>Refuse OtherKind
| Some (Candidate true _)=>Refuse RootCollision | Some (Candidate false obj)=>Allow obj end.
Theorem selected_exact {I A} (c:I->option(entry A)) id obj :
  select (c id)=Allow obj <-> c id=Some(Candidate false obj).
Proof. destruct (c id) as [[|[] x]|]; simpl; intuition congruence. Qed.

(* Composition after verified catalog recovery under the existing claim. Its
   initial sync can settle earlier I/O. Model only starting this request's
   own mutation, not that no kernel I/O ever occurs on a refused request. *)
Inductive action := ExposeReader | StartTakeover.
Definition continue {A B} (r:result A) (f:A->list action * B) := match r with
| Refuse p => ([],Refuse p) | Allow v => let '(trace,b):=f v in (trace,Allow b) end.
Definition mount {A} m (e:option(entry A)) := continue (select e) (fun x =>
  ([match m with View=>ExposeReader | Edit=>StartTakeover end],x)).
Theorem refusal_no_effect {A B} (r:result A) (f:A->list action * B) p :
  r=Refuse p -> continue r f=([],Refuse p).
Proof. now intros ->. Qed.
Theorem takeover_exact {I A} (c:I->option(entry A)) id m obj :
  mount m (c id)=([StartTakeover],Allow obj) <-> m=Edit /\ c id=Some(Candidate false obj).
Proof. destruct m; destruct (c id) as [[|[] x]|]; cbn; intuition congruence. Qed.
Theorem reasons_exact {A} (e:option(entry A)) m p : mount m e=([],Refuse p) <->
  (e=None /\ p=Missing) \/ (e=Some Other /\ p=OtherKind) \/
  (exists x,e=Some(Candidate true x) /\ p=RootCollision).
Proof. destruct m; destruct e as [[|[] x]|]; destruct p; cbn; split; intros H;
  repeat match goal with H:_\/_ |- _ => destruct H | H:exists _,_ |- _=>destruct H | H:_/\_ |- _ =>destruct H end;
  try congruence; eauto 8.
Qed.

(* Project one authenticated catalog row into the common selector. A volume
   carries its logical capacity; never take that value from another row. *)
Inductive row (F V:Type) := Filesystem (collision:bool) (fs:F) | Volume (capacity:V).
Arguments Filesystem {F V}. Arguments Volume {F V}.
Definition for_filesystem {F V} (r:row F V) := match r with
| Filesystem b fs=>Candidate b fs | Volume _=>Other end.
Definition for_volume {F V} (r:row F V) := match r with
| Filesystem _ _=>Other | Volume capacity=>Candidate false capacity end.
Theorem filesystem_row_exact {I F V} (c:I->option(row F V)) id obj :
 select (option_map for_filesystem (c id))=Allow obj <-> c id=Some(Filesystem false obj).
Proof. destruct (c id) as [[[] x|v]|]; cbn; intuition congruence. Qed.
(* Read-only block admission uses the same typed capacity as writer admission,
   but never starts takeover, irrespective of the free suffix. *)
Theorem volume_mode_exact {I F V} (c:I->option(row F V)) id m cap :
 mount m (option_map for_volume (c id))=
 ([match m with View=>ExposeReader | Edit=>StartTakeover end],Allow cap) <-> c id=Some(Volume cap).
Proof. destruct m;destruct (c id) as [[b x|v]|]; cbn; intuition congruence. Qed.
Theorem export_exact {I F V} (c:I->option(row F V)) id capacity :
 mount Edit (option_map for_volume (c id))=([StartTakeover],Allow capacity) <-> c id=Some(Volume capacity).
Proof. apply (volume_mode_exact c id Edit capacity). Qed.
Theorem export_refuses {F V} (r:option(row F V)) p :
 mount Edit (option_map for_volume r)=([],Refuse p) <->
 (r=None /\ p=Missing) \/ (exists b x,r=Some(Filesystem b x) /\ p=OtherKind).
Proof. destruct r as [[b x|v]|]; destruct p; cbn; split; intros H;
 repeat match goal with H:_\/_ |- _ => destruct H | H:exists _,_ |- _=>destruct H | H:_/\_ |- _=>destruct H end;
 try congruence; eauto 8. Qed.

(* Explicit-device dataset creation, property changes, rename and destroy
   prepare metadata after live routing but before taking an offline claim. *)
Inductive offline_dataset_setup_result := ClaimForDatasetEdit | RefuseDatasetJson | RefuseDatasetText.
Definition offline_dataset_setup (prepared json : bool) :=
  if prepared then ClaimForDatasetEdit else if json then RefuseDatasetJson else RefuseDatasetText.

Theorem failed_metadata_setup_refuses_dataset_edit_before_claim json :
  offline_dataset_setup false json = (if json then RefuseDatasetJson else RefuseDatasetText).
Proof. reflexivity. Qed.

Print Assumptions failed_metadata_setup_refuses_dataset_edit_before_claim.

(* The ordinary create path checks the immediate parent of a nested name.
   A top-level name has no parent lookup, even on a Pool without root. *)
Inductive create_parent_kind := ParentFilesystem | ParentOther.
Definition create_parent_allowed (nested : bool) (parent : option create_parent_kind) :=
  if nested then
    match parent with Some ParentFilesystem => true | _ => false end
  else true.

Theorem nested_create_requires_filesystem_parent parent :
  create_parent_allowed true parent = true <-> parent = Some ParentFilesystem.
Proof. destruct parent as [[]|]; simpl; intuition discriminate. Qed.

Theorem top_level_create_does_not_require_a_parent :
  create_parent_allowed false None = true.
Proof. reflexivity. Qed.

Print Assumptions nested_create_requires_filesystem_parent.
Print Assumptions top_level_create_does_not_require_a_parent.

(* Rename uses the same destination-parent rule as create. Rejected moves
   leave the entire catalog unchanged; a top-level move still has no parent. *)
Definition rename_catalog {A : Type} nested parent (before proposed : A) :=
  if create_parent_allowed nested parent then proposed else before.

Theorem rename_under_nonfilesystem_preserves_catalog {A : Type} parent (before proposed : A) :
  parent <> Some ParentFilesystem ->
  rename_catalog true parent before proposed = before.
Proof. destruct parent as [[]|]; simpl; intuition congruence. Qed.

Print Assumptions rename_under_nonfilesystem_preserves_catalog.

(* After validating the parent kind, offline create and rename can publish
   beneath that same parent, but not a same-name replacement. *)
Definition offline_edit_beneath_parent {A : Type} (admitted recovered : option nat) (before proposed : A) :=
  match admitted, recovered with
  | Some a, Some r => if Nat.eqb a r then proposed else before
  | None, None => proposed
  | _, _ => before
  end.

Theorem offline_edit_replaced_parent_preserves_catalog {A : Type}
    admitted recovered (before proposed : A) :
  admitted <> recovered -> offline_edit_beneath_parent admitted recovered before proposed = before.
Proof.
  destruct admitted as [a|], recovered as [r|]; cbn; try congruence.
  destruct (Nat.eqb_spec a r); congruence.
Qed.

Print Assumptions offline_edit_replaced_parent_preserves_catalog.

(* The receipt starts after clean export. An output failure cannot undo the
   creation or make the command report successful delivery. *)
Definition deliver_offline_creation {Dataset : Type} (created : Dataset)
    (exported written flushed : bool) :=
  if exported then
    if andb written flushed then (true, None) else (false, Some created)
  else (false, None).

Theorem failed_offline_creation_receipt_preserves_created_dataset
    {Dataset : Type} (created : Dataset) written flushed :
  written = false \/ flushed = false ->
  deliver_offline_creation created true written flushed = (false, Some created).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_offline_creation_receipt_preserves_created_dataset.

(* Delivery does not change a refusal's status or reason, whether it came
   from discovery, catalog admission, or a later failed edit. *)
Definition deliver_dataset_refusal {Reason : Type} (reason : Reason)
    (written flushed : bool) :=
  (false, if written && flushed then None else Some reason).

Theorem failed_dataset_refusal_delivery_preserves_reason
    {Reason : Type} (reason : Reason) written flushed :
  written = false \/ flushed = false ->
  deliver_dataset_refusal reason written flushed = (false, Some reason).
Proof. destruct written, flushed; simpl; intuition discriminate. Qed.

Print Assumptions failed_dataset_refusal_delivery_preserves_reason.
