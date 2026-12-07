(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* The manifest is pinned by recovery or the writer's successful publication.
   Both reads refer to that pin. The second follows the edge from the first;
   neither re-walks the label tips, inode table or file payloads. *)
Definition capture_with {M E R:Type} (bind:M->((E*E)->R)->R) (tables:M) (names:E->E->R) :=
 bind tables (fun pair => names (fst pair) (snd pair)).
Section Capture.
Context {Medium Manifest Edge Rows:Type}.
Variables (tables:Medium->Manifest->option (Edge*Edge)) (names:Medium->Edge->option Rows).
Definition capture disk pin := capture_with
    (fun pair next => match pair with Some edges=>next edges|None=>None end)
    (tables disk pin) (fun d _=> names disk d).
Definition directory disk pin := capture_with
    (fun pair next => match pair with Some edges=>next edges|None=>None end)
    (tables disk pin) (fun d i=>option_map (fun rows=>(rows,i)) (names disk d)).
Theorem directory_exact disk pin rows i : directory disk pin=Some(rows,i) <-> exists d,
 tables disk pin=Some(d,i) /\ names disk d=Some rows.
Proof. unfold directory,capture_with. destruct (tables disk pin) as [[d e]|] eqn:H;cbn;
 [destruct (names disk d) as [r|] eqn:N|];split;try discriminate.
 - intros [= <- <-];eauto.
 - intros (x&[= <- <-]&A);cbn;congruence.
 - intros (x&[= <- <-]&A);congruence.
 - intros (x&D&_);discriminate. Qed.
Theorem capture_exact disk pin rows : capture disk pin=Some rows <-> exists d i,
 tables disk pin=Some(d,i) /\ names disk d=Some rows.
Proof. unfold capture,capture_with. destruct (tables disk pin) as [[d i]|] eqn:H;split.
 - intro E; exists d,i;auto.
 - intros (x&y&[= <- <-]&A);exact A.
 - discriminate.
 - intros (x&y&E&_);discriminate. Qed.
Theorem capture_local a b pin : tables a pin=tables b pin ->
 (forall d i,tables a pin=Some(d,i) -> names a d=names b d) -> capture a pin=capture b pin.
Proof. unfold capture,capture_with;intros H N;rewrite <-H;destruct (tables a pin) as [[d i]|] eqn:R;[apply (N d i eq_refl)|reflexivity]. Qed.
End Capture.

(* GETATTR on the synthetic root starts one level above a pinned directory
   stream: the catalog binds the requested dataset to its typed manifest. *)
Definition resolve_with {A B C:Type} (bind:A->(B->C)->C) binding manifest := bind binding manifest.
Section HeldRoot.
Context {Medium Pin Id Manifest Leaves:Type}.
Variables (catalog:Medium->Pin->Id->option Manifest) (tables:Medium->Id->Manifest->option Leaves).
Definition resolve disk pin id := resolve_with
 (fun b next=>match b with Some m=>next m|None=>None end) (catalog disk pin id) (tables disk id).
Theorem resolve_exact disk pin id leaves : resolve disk pin id=Some leaves <->
 exists m,catalog disk pin id=Some m /\ tables disk id m=Some leaves.
Proof. unfold resolve,resolve_with. destruct (catalog disk pin id) as [m|] eqn:C;split.
 - intro T;exists m;auto.
 - intros (x&[= <-]&T);exact T.
 - discriminate.
 - intros (x&H&_);discriminate. Qed.
Theorem resolve_local a b pin id : catalog a pin id=catalog b pin id ->
 (forall m,catalog a pin id=Some m -> tables a id m=tables b id m) -> resolve a pin id=resolve b pin id.
Proof. unfold resolve,resolve_with;intros C T;rewrite <-C;destruct (catalog a pin id);auto. Qed.
End HeldRoot.
