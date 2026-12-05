(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Lia.
Require Import EditReserve EditPublication.
Require FileProducer FrameJoin.
Import ListNotations.

Inductive instruction := Append (f:frame) | BeginLabels.
Definition finish_with {T} (allocator labels:T) := [allocator; labels].
Definition seal := finish_with (Append Allocator) BeginLabels.
Definition program frames := map Append frames ++ [BeginLabels].
Lemma file_ends_in_seal next ords ind birth : exists prefix,
  writes next ords ind birth=prefix++[Allocator] /\ program (writes next ords ind birth)=map Append prefix++seal.
Proof.
  exists (data_writes next ords ++ maybe_map ind ++ (if birth then [Names] else []) ++ [Inodes;Manifest;Catalog]).
  unfold writes,metadata,program,seal,finish_with. destruct birth; rewrite ?map_app; cbn; rewrite <- !app_assoc; auto.
Qed.

Section Sequence.
Context {image ref:Type}.
Local Abbreviation command := (@FrameJoin.command image ref).
Local Abbreviation event := (@FrameJoin.event image ref).
Variable eq_image : forall a b:image, {a=b}+{a<>b}.
Variable prepare : frame -> nat -> command.
Variable env : command -> @FileProducer.replies image ref.
Variable covered : command -> bool.
Variable valid : ref -> image -> Prop.
(* prepare_image binds the frame to the current append cursor. A successful
   sync covers this submitted image at that destination; a failed sync makes
   no assertion about the physical outcome. *)
Hypothesis extent_at : forall f n, FrameJoin.extent (FrameJoin.dest (prepare f n))=n.
Hypothesis covers : forall c, FileProducer.sync_ok (env c)=true -> covered c=true.
Definition once c n := FileProducer.run c eq_image (env c) false n.
Definition project c n h := FileProducer.project c (covered c) (FileProducer.log (once c n)) h.
Fixpoint execute code n (h:list event) : option (list event) := match code with
  | []=>None | BeginLabels::_=>Some h | Append f::rest=>let c:=prepare f n in let o:=once c n in
    match FileProducer.result o with FileProducer.Failed _=>None | FileProducer.Confirmed _=>
      execute rest (FileProducer.next o) (project c n h) end end.
Fixpoint bound frames n := match frames with []=>[] | f::rest=>prepare f n :: bound rest (n+4096) end.
Lemma confirmed_state c n target : FileProducer.result (once c n)=FileProducer.Confirmed target ->
  target=c /\ FileProducer.next (once c n)=FileProducer.end_offset c /\
  forall h, project c n h=FrameJoin.MediumFence c :: FrameJoin.IssueWrite c :: h.
Proof.
  intro R. apply FileProducer.confirmation_iff in R as [-> [A [B [C [D E]]]]].
  unfold project,once. rewrite FileProducer.implements_spec. unfold FileProducer.spec. rewrite A,B,C,D,E.
  unfold FileProducer.same; destruct (eq_image _ _) as [_|N]; [|congruence].
  cbn [FileProducer.next FileProducer.log FileProducer.project fold_right negb]; rewrite (covers _ C); auto.
Qed.
(* Newest events first. Each pair names the exact commanded image, reference
   and placement. No ambient fence or fence for a sibling can count instead. *)
Definition evidence (cs:list command) : list event := flat_map (fun c=>[FrameJoin.MediumFence c; FrameJoin.IssueWrite c]) (rev cs).
Theorem entered_labels_trace frames n h h' : execute (program frames) n h=Some h' ->
 h'=evidence (bound frames n)++h /\ forall slot, FrameJoin.run valid h slot -> FrameJoin.run valid h' slot.
Proof.
  revert n h h'. induction frames as [|f rest IH]; intros n h h' OK; cbn [program map app execute] in OK.
  - inversion OK; split; auto.
  - set (c:=prepare f n) in *. destruct (FileProducer.result (once c n)) as [p|target] eqn:R; [discriminate|].
    destruct (confirmed_state _ _ _ R) as [-> [Next Hist]].
    assert (N:FileProducer.next (once c n)=n+4096) by (rewrite Next; unfold FileProducer.end_offset,c; now rewrite extent_at).
    rewrite N in OK. destruct (IH _ _ _ OK) as [Trace Run]. split.
    + rewrite Trace,Hist. cbn [bound]. unfold evidence. cbn [rev]; rewrite flat_map_app,<- app_assoc; reflexivity.
    + intros slot Before. apply Run. eapply FileProducer.confirmed_refines in R; [exact (proj1 R)|apply covers|exact Before].
Qed.
Lemma evidence_fenced cs h c : In c cs -> FrameJoin.fenced c (evidence cs++h).
Proof. unfold evidence. intro H. apply (proj1 (in_rev cs c)) in H. apply in_split in H as [a [b E]].
  rewrite E,flat_map_app; cbn [flat_map app]. exists (flat_map (fun x=>[FrameJoin.MediumFence x;FrameJoin.IssueWrite x]) a),
    (FrameJoin.IssueWrite c :: flat_map (fun x=>[FrameJoin.MediumFence x;FrameJoin.IssueWrite x]) b ++ h).
  rewrite <-app_assoc; split; [reflexivity|now left]. Qed.
Theorem every_append_fenced frames n h h' : execute (program frames) n h=Some h' ->
  forall c, In c (bound frames n) -> FrameJoin.fenced c h'.
Proof. intros OK c InC; rewrite (proj1 (entered_labels_trace _ _ _ _ OK)); now apply evidence_fenced. Qed.
Theorem failed_allocator_no_labels n h p : FileProducer.result (once (prepare Allocator n) n)=FileProducer.Failed p ->
 execute seal n h=None.
Proof. intro F; cbn [seal finish_with execute]; now rewrite F. Qed.
(* Interpret the fence through the device contract, only on the captured
   append destinations. No assumptions about failed writes or older history. *)
Theorem durable_images frames n h h' (read:FrameJoin.destination->option image) :
  execute (program frames) n h=Some h' ->
  let cs:=bound frames n in
  (forall c, In c cs -> FrameJoin.fenced c h' -> read (FrameJoin.dest c)=Some (FrameJoin.image c)) ->
  map (fun c=>read (FrameJoin.dest c)) cs = map (fun c=>Some (FrameJoin.image c)) cs.
Proof. intros OK cs Medium; apply map_ext_in; intros c Member; apply Medium; auto.
  now apply (every_append_fenced _ _ _ _ OK). Qed.
Lemma ordinal_extent frames n i c : nth_error (bound frames n) i=Some c ->
 FrameJoin.extent (FrameJoin.dest c)=n+i*4096.
Proof. revert n i; induction frames as [|f rest IH]; intros n [|i] H; cbn [bound nth_error] in H;
 try discriminate. inversion H; rewrite extent_at; cbn; lia.
 specialize (IH _ _ H); rewrite IH; lia. Qed.
End Sequence.
