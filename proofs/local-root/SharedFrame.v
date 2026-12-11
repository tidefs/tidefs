(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith Strings.String.
Import ListNotations.
Definition repeat_with {B A} (branch:B->A->A->A) (same:B) (reuse conflict:A) :=
 branch same reuse conflict.

Section Walk.
Context {Placement : Type}.
Variable equal : Placement -> Placement -> bool.
Hypothesis reflects : forall a b, equal a b = true <-> a = b.
Variable authentic : Placement -> bool.
(* The mark is for this one locked walk. A subsequent edge cannot run
   after a read failure. Match full member, position, allocation identity,
   frame identity, size and digest, not only physical offset. *)
Definition observation (seen : option Placement) p :=
  match seen with None => authentic p
  | Some q => repeat_with (fun yes a b=>if yes:bool then a else b) (equal q p) true false end.
Theorem no_lost_authentication seen p :
  (forall q, seen = Some q -> authentic q = true) ->
  observation seen p = true -> authentic p = true.
Proof.
  intros H; destruct seen as [q|]; simpl; auto.
  unfold repeat_with;destruct (equal q p) eqn:E;[|discriminate].
  intros _;apply reflects in E;subst;auto.
Qed.
Theorem conflicting_binding_refused p q : p <> q -> observation (Some q) p = false.
Proof.
  intros N; simpl; unfold repeat_with; destruct (equal q p) eqn:E; auto.
  apply reflects in E; subst; contradiction.
Qed.
(* Vacant inserts once. A repeat either uses that same binding or fails;
   rejection does not replace the first observation. *)
Inductive visit := First | Repeat | Conflict.
Definition bind seen p := match seen with
 | None=>(First,Some p)
 | Some q=>repeat_with (fun yes a b=>if yes:bool then a else b)
    (equal q p) (Repeat,seen) (Conflict,seen) end.
Theorem occupied_exact q p : fst (bind (Some q) p)=Repeat <-> q=p.
Proof.
 cbn;unfold repeat_with;destruct (equal q p) eqn:E;split.
 - intros _;now apply reflects in E.
 - reflexivity.
 - discriminate.
 - intros ->;rewrite (proj2 (reflects p p) eq_refl) in E;discriminate.
Qed.
Theorem occupied_unchanged q p : snd (bind (Some q) p)=Some q.
Proof. cbn;unfold repeat_with;destruct (equal q p);reflexivity. Qed.
Theorem repeat_keeps_logical_binding {Id Bytes:Type} (key:Placement->Id) (contents:Placement->Bytes) q p :
 fst (bind (Some q) p)=Repeat -> key q=key p /\ contents q=contents p.
Proof. intro H;apply occupied_exact in H;now subst q. Qed.
End Walk.
(* The graph does not consume frame bytes. Both implementations take the
   same first-observation branch and propagate the same verifier failure. *)
Definition first_with {B A} (branch:B->A->A->A) (first:B) (verify skip:A) :=
 branch first verify skip.
Section Projection.
Context {Err Payload:Type}.
Definition erase (r:Err+Payload) : Err+unit := match r with
 | inl e=>inl e | inr _=>inr tt end.
Definition verify_only first (read:Err+Payload) :=
 first_with (fun yes a b=>if yes:bool then a else b) first (erase read) (inr tt).
Theorem verification_exact first (read:Err+Payload) :
 verify_only first read=match first with true=>erase read | false=>inr tt end.
Proof. destruct first;reflexivity. Qed.
Theorem first_failure e : forall read, read=inl e -> verify_only true read=inl e.
Proof. intros read ->;reflexivity. Qed.
Theorem repeat_skips_verification read : verify_only false read=inr tt.
Proof. reflexivity. Qed.
End Projection.
(* In a deferred walk placement admission is unchanged. The marked data
   must all authenticate before any consumer receives the walk's result. *)
Definition verify_now first deferred := first && negb deferred.
Theorem verify_on_accept first deferred verified_here verified_marked :
  first = true ->
  (verify_now first deferred = true -> verified_here = true) ->
  (deferred = true -> verified_marked = true) ->
  verified_here = true \/ verified_marked = true.
Proof. intros ->; destruct deferred; cbn; auto. Qed.
(* Retain structural facts only for the same exact bindings. Receipt
   validity still depends on a fresh authentication for every named sector. *)
Definition match_source same_roots same_frontier := same_roots && same_frontier.
Theorem reuse_requires_fresh_authentication {P : Type} (named : list P)
    (fresh : P -> bool) same_roots same_frontier :
  match_source same_roots same_frontier = true -> forallb fresh named = true ->
  same_roots = true /\ same_frontier = true /\ forall p, In p named -> fresh p = true.
Proof. unfold match_source; rewrite andb_true_iff, forallb_forall; tauto. Qed.
(* The template is verified for this same binding; a successful fast
   confirmation is equivalent to exact bytes, not just digest equality. *)
Section Image.
Context {Bytes : Type} (eq_bytes : forall a b : Bytes, {a=b}+{a<>b}).
Variable verify : Bytes -> bool.
Definition different seen template := if eq_bytes seen template then false else true.
Theorem exact_image_authenticates seen template :
  verify template = true -> different seen template = false ->
  seen = template /\ verify seen = true.
Proof. unfold different; destruct (eq_bytes seen template) as [->|N]; auto; discriminate. Qed.
End Image.
Local Open Scope string_scope.
Set Printing Width 10000.
Definition binding_code := repeat_with
 (fun b yes no=>"{ if "++b++" { "++yes++" } else { "++no++" } }")
 "prior == p" "Ok(false)" "Err(Error::ConflictingRetainedSlot { generation, offset: p.offset })".
Redirect "read-shared-frame" Eval vm_compute in binding_code.
Definition verify_shared_code := first_with
 (fun b yes no=>"{ if "++b++" { "++yes++" } else { "++no++" } }")
 "self.shared_frame(p)? && !self.defer_data" "self.reader.verify_frame(&p)" "Ok(())".
Redirect "verify-shared-data" Eval vm_compute in verify_shared_code.

Redirect "match-intent-source" Eval vm_compute in "same_roots && same_frontier".

Redirect "different-frame-image" Eval vm_compute in "seen != image".

(* Native retained walks reuse only an exact binding authenticated in an
   earlier root of this walk. The port observes a stable image during the
   walk; no observations are transferred to a later invocation. *)
Section RetainedWalk.
Context {Placement : Type}.
Variable equal : Placement -> Placement -> bool.
Hypothesis reflects : forall a b, equal a b = true <-> a = b.
Variable authentic : Placement -> bool.
Definition retained_data (earlier : list Placement) p :=
  first_with (fun yes a b => if yes:bool then a else b)
    (existsb (fun q => equal q p) earlier) true (authentic p).
Theorem retained_data_exact earlier p :
  (forall q, In q earlier -> authentic q = true) ->
  retained_data earlier p = authentic p.
Proof.
  intros H; unfold retained_data, first_with.
  destruct (existsb (fun q => equal q p) earlier) eqn:E; [|reflexivity].
  apply existsb_exists in E as (q & I & EQ).
  apply reflects in EQ; subst q; symmetry; now apply H.
Qed.
Theorem new_walk_requires_authentication p : retained_data [] p = authentic p.
Proof. reflexivity. Qed.
End RetainedWalk.

Definition verify_native_data_code := first_with
 (fun b yes no=>"{ if "++b++" { "++yes++" } else { "++no++" } }")
 "(self.mark)(edge)?" "Ok(())" "read_payload(&edge, sector, self.read, self.hash).map(|_| ())".
Redirect "verify-native-retained-data" Eval vm_compute in verify_native_data_code.

(* This cache retains only a deterministic function result. The input of
   every invocation is obtained as before, including reads of published bytes.
   No edge, I/O result, comparison against the expected digest or freshness
   decision is carried by a cached digest. Slot collisions can only cost time. *)
Section ByteMemo.
Context {Bytes Digest : Type}.
Variable digest : Bytes -> Digest.
Variable same : Bytes -> Bytes -> bool.
Hypothesis reflects : forall a b, same a b = true -> a = b.
Definition digest_from (entry : option (Bytes * Digest)) fresh :=
  match entry with
  | Some (prior, result) => if same prior fresh then result else digest fresh
  | None => digest fresh
  end.
Definition valid_entry (entry : option (Bytes * Digest)) :=
  forall prior value, entry = Some (prior, value) -> value = digest prior.
Theorem cached_digest_is_of_fresh_bytes entry fresh :
  valid_entry entry -> digest_from entry fresh = digest fresh.
Proof.
  intros H; destruct entry as [[prior result]|]; simpl; [|reflexivity].
  destruct (same prior fresh) eqn:E; [|reflexivity].
  apply reflects in E; subst; apply H; reflexivity.
Qed.
Theorem digest_insert_preserves_valid fresh :
  valid_entry (Some (fresh, digest fresh)).
Proof. unfold valid_entry; intros ? ? H; now inversion H. Qed.
End ByteMemo.

(* The raw-frame memo stores only the outcome of checking a full wire
   frame at its exact indexed location. The fresh input includes the
   complete header and tail. A failed positioned read has no input to
   compare; a current map and receipt must authorize the result separately. *)
Section RawFrameMemo.
Context {Frame : Type}.
Variable verify : Frame -> bool.
Variable same : Frame -> Frame -> bool.
Hypothesis reflects : forall a b, same a b = true -> a = b.

Definition read_verified_frame (saved : option Frame) (fresh : option Frame)
    (current_map current_receipt : bool) : bool :=
  match fresh with
  | None => false
  | Some bytes => current_map && current_receipt &&
      digest_from verify same (option_map (fun prior => (prior, true)) saved) bytes
  end.

Theorem complete_frame_memo_preserves_live_checks saved fresh map receipt :
  (forall prior, saved = Some prior -> verify prior = true) ->
  read_verified_frame saved fresh map receipt =
    match fresh with None => false | Some bytes => map && receipt && verify bytes end.
Proof.
  intros H; destruct fresh as [bytes|]; [|reflexivity].
  unfold read_verified_frame.
  rewrite (cached_digest_is_of_fresh_bytes verify same reflects); [reflexivity|].
  destruct saved as [prior|]; simpl; unfold valid_entry; intros p v E; [|discriminate].
  inversion E; subst. symmetry. apply H. reflexivity.
Qed.

Theorem unreadable_frame_cannot_reuse_verification saved map receipt :
  read_verified_frame saved None map receipt = false.
Proof. reflexivity. Qed.
End RawFrameMemo.

Print Assumptions complete_frame_memo_preserves_live_checks.
Print Assumptions unreadable_frame_cannot_reuse_verification.
