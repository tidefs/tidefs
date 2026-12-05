(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require Frame Row Catalog FilesystemTrace PoolTrace ManifestAppend FileProducer FrameJoin VolumeRange.
Import ListNotations.
Definition blocks := list (nat*list N).
Definition refs := list (nat*FilesystemTrace.placement).
Definition chunk_key id g i := Frame.K Frame.Data PoolTrace.raw_name g (N.of_nat i) id.
Local Abbreviation command := (@FrameJoin.command (list N) Frame.reference).
Record binding := Bind { name:FrameJoin.tag; ticket:FrameJoin.ticket; handle:FrameJoin.handle; pool:FrameJoin.pool; device:FrameJoin.member }.
Definition cmd t g a r b : command := FrameJoin.Join (name t) (ticket t) (handle t)
 (FrameJoin.Place (pool t) (device t) (N.to_nat a) (FrameJoin.Generation (N.to_nat g)) (FrameJoin.Generation 1)) r b.
Section Medium.
Variables (hash:Frame.hash_fn) (m:Frame.member) (size:N) (id:list N) (g:N) (t:binding)
 (replies:command->@FileProducer.replies (list N) Frame.reference).
Local Abbreviation read disk := (FilesystemTrace.fetch hash disk m size).
Definition once c a := FileProducer.run c (list_eq_dec N.eq_dec) (replies c) false (N.to_nat a).
Lemma confirmed a r b target : let c:=cmd t g a r b in FileProducer.result (once c a)=FileProducer.Confirmed target ->
 target=c /\ FileProducer.read_at (replies c)=Some b /\ N.of_nat (FileProducer.next (once c a))=(a+Frame.block)%N.
Proof. cbv zeta;set (c:=cmd t g a r b);intro H;pose proof H as OK;apply FileProducer.confirmation_iff in H as [-> (A&W&S&R&V)].
 split;auto;split;auto. unfold once;rewrite FileProducer.implements_spec;unfold FileProducer.spec;rewrite A,W,S,R,V. unfold FileProducer.same;destruct (list_eq_dec _ _ _) as [_|N];[|congruence].
 change (N.of_nat (N.to_nat a + 4096)=(a+Frame.block)%N);rewrite Nat2N.inj_add,N2Nat.id;reflexivity. Qed.
Definition receipt a u := let '(i,bytes):=u in if Frame.slot size a then match Frame.writer hash (chunk_key id g i) bytes with Some (r,b)=>
 let c:=cmd t g a r b in let o:=once c a in match FileProducer.result o,FileProducer.read_at (replies c) with FileProducer.Confirmed _,Some seen=>
 Some (FilesystemTrace.P a 1 r,N.of_nat (FileProducer.next o),seen)|_,_=>None end|None=>None end else None.
Lemma receipt_exact a i bytes p n seen : receipt a (i,bytes)=Some (p,n,seen) -> exists r,
 p=FilesystemTrace.P a 1 r /\ n=(a+Frame.block)%N /\ Frame.slot size a=true /\ Frame.writer hash (chunk_key id g i) bytes=Some (r,seen).
Proof. unfold receipt;destruct (Frame.slot _ _) eqn:S;try discriminate;destruct (Frame.writer _ _ _) as [[r b]|] eqn:W;try discriminate;
 destruct (FileProducer.result _) as [err|target] eqn:H;try discriminate;apply confirmed in H as [_ [R N]];rewrite R,N;intros [= <- <- <-];exists r;auto. Qed.
Fixpoint stage a disk (us:blocks) : option (Frame.disk*N*refs) := match us with []=>Some (disk,a,[]) | (i,bytes)::rest=>
 match receipt a (i,bytes) with Some (p,n,seen)=>match stage n (ManifestAppend.append disk a seen) rest with
 Some (after,last,ps)=>Some (after,last,(i,p)::ps)|_=>None end|_=>None end end.
Lemma prefix_unchanged a disk us after last ps : stage a disk us=Some (after,last,ps) -> (forall z,(z<a)%N -> after z=disk z) /\ last=(a+N.of_nat (length us)*Frame.block)%N.
Proof. revert a disk after last ps;induction us as [|[i bs] rest IH];intros a disk after last ps;cbn [stage];[intros [= <- <- <-];cbn;split;auto;lia|].
 destruct (receipt _ _) as [[[p n] seen]|] eqn:C;try discriminate;destruct (stage _ _ _) as [[[disk' end'] rs]|] eqn:T;try discriminate;intros [= <- <- <-];
 destruct (receipt_exact _ _ _ _ _ _ C) as (r&->&->&_);destruct (IH _ _ _ _ _ T) as [Keep End];split.
 - intros z Z;rewrite Keep by (unfold Frame.block;lia);unfold ManifestAppend.append;destruct (N.eqb_spec z a);congruence || lia.
 - cbn [length];rewrite Nat2N.inj_succ,End;nia. Qed.
Lemma fetch_at before after p : after (FilesystemTrace.address p)=before (FilesystemTrace.address p) -> read after p=read before p.
Proof. intro H;unfold FilesystemTrace.fetch,Frame.read_frame;now rewrite H. Qed.
Definition native (u:nat*list N) := Frame.typed (chunk_key id g (fst u)).
Theorem final_frames a disk us after last ps : Forall native us -> stage a disk us=Some (after,last,ps) -> Forall2 (VolumeRange.records (read after)) us ps.
Proof. revert a disk after last ps;induction us as [|[i bs] rest IH];intros a disk after last ps Nat;cbn [stage];[intros [= <- <- <-];constructor|].
 inversion Nat as [|? ? K Ks];subst;destruct (receipt _ _) as [[[p n] seen]|] eqn:C;try discriminate;destruct (stage _ _ _) as [[[disk' end'] rs]|] eqn:T;try discriminate;intros [= <- <- <-].
 destruct (receipt_exact _ _ _ _ _ _ C) as (r&->&->&S&W). constructor;[|now apply (IH _ _ _ _ _ Ks T)]. unfold VolumeRange.records;cbn [fst snd];split;auto.
 destruct (prefix_unchanged _ _ _ _ _ _ T) as [Keep _]. assert (At:disk' a=Some seen) by (rewrite Keep by (unfold Frame.block;lia);unfold ManifestAppend.append;now rewrite N.eqb_refl).
 unfold FilesystemTrace.fetch,Frame.read_frame;cbn [FilesystemTrace.allocation FilesystemTrace.address FilesystemTrace.expected Frame.admission_checks Frame.admits forallb];rewrite (proj2 (Frame.same_member_exact _ _) eq_refl),S,At;cbn.
 eapply Frame.writer_reader;[exact K|exact W]. Qed.
Theorem appended_byte a disk page cap start input us after last ps q old holes : 0<page -> start+length input<=cap -> q<cap ->
 (forall i p,old i=Some p -> (FilesystemTrace.address p<a)%N) -> Forall native us ->
 VolumeRange.plan (VolumeRange.view (read disk) holes old) page cap start input=Some us -> stage a disk us=Some (after,last,ps) ->
 option_map (fun bytes=>nth (q mod page) bytes 0%N) (VolumeRange.view (read after) holes (VolumeRange.install old ps) (q/page))=
 if (start<=?q) && (q<?start+length input) then Some (nth (q-start) input 0%N) else option_map (fun bytes=>nth (q mod page) bytes 0%N) (VolumeRange.view (read disk) holes old (q/page)).
Proof. intros P B Q Past Nat Plan W;eapply VolumeRange.placement_readback;try eassumption;[eapply final_frames;eassumption|].
 intros i _;unfold VolumeRange.view;destruct (old i) as [p|] eqn:O;auto;apply fetch_at;apply (proj1 (prefix_unchanged _ _ _ _ _ _ W));eapply Past;eassumption. Qed.
(* A second physical observation is needed only for a receipt followed by
   another append. The last receipt just compared its entire frame image. *)
Definition older_count {T} (pred:T->T) n := pred n.
Definition compare obs (pair:(nat*list N)*(nat*FilesystemTrace.placement)) :=
 let '(u,p):=pair in match obs (snd p) with Some bytes=>Frame.equal bytes (snd u) |None=>false end.
Definition review obs pairs := forallb (compare obs) (firstn (older_count Nat.pred (length pairs)) pairs).
Theorem review_earlier obs pre last : review obs (pre++[last])=true <-> forall u p, In (u,p) pre -> obs (snd p)=Some (snd u).
Proof. unfold review,older_count;rewrite length_app;replace (Nat.pred (length pre+length [last])) with (length pre) by (cbn;lia).
 destruct (Catalog.cut pre [last]) as [-> _];rewrite forallb_forall;split.
 - intros F u p I;specialize (F _ I);cbn [compare] in F;destruct (obs (snd p));try discriminate;apply Frame.equal_true in F;congruence.
 - intros F [u p] I;cbn [compare];rewrite (F u p I);apply Frame.equal_true;reflexivity. Qed.
Lemma recorded_pairs (obs:FilesystemTrace.placement->option (list N)) (us:blocks) (ps:refs) : Forall2 (VolumeRange.records obs) us ps -> forall u p,In (u,p) (combine us ps) -> obs (snd p)=Some (snd u).
Proof. induction 1;cbn [combine In];[tauto|];intros u p [[= <- <-]|I];[apply H|auto]. Qed.
Theorem stage_passes_review a disk us after last ps : Forall native us -> stage a disk us=Some (after,last,ps) -> review (read after) (combine us ps)=true.
Proof. intros Nat W;destruct (rev (combine us ps)) as [|z zs] eqn:E;apply (f_equal (@rev _)) in E;rewrite rev_involutive in E;rewrite E;[reflexivity|].
 cbn [rev];apply review_earlier;intros u p I;eapply recorded_pairs;[eapply final_frames;eassumption|rewrite E;apply in_or_app;now left]. Qed.
End Medium.
