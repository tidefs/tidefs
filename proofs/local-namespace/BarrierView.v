(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require HeldBarrier TakeoverReceipt RootImage.
(* The member returns both fields. The block audit projects the generation;
   a projection is not a member receipt. No injectivity of digests is used. *)
Definition stamp (r:RootCatalog.record) := (RootHeader.generation (RootCatalog.head r),RootCatalog.stamp r).
Inductive fault := NotOwner | Sync | Graph | Target.
Section Medium.
Variables (seal:RootHeader.octets->RootHeader.octets) (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N)
 (rows:N->list(list N)->list(list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (old:RootCatalog.record) (roots:RootReferences.roots) (digest:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots digest).
Local Abbreviation even := (N.even (RootHeader.generation (RootCatalog.head old))).
Definition held d := match RootImage.read seal ctx size d even with None=>None |Some q=>
 TakeoverReceipt.held_view hash d ctx size rows eqp eqk eqc links (VolumeCut.version tip) even
 (RootImage.p q) (RootImage.b q) (RootImage.x q) (RootImage.y q) old roots digest cursor end.
Lemma source d v : held d=Some v -> SelectedFile.source v=tip.
Proof. unfold held;destruct (RootImage.read _ _ _ _ _) as [q|];[apply TakeoverReceipt.held_source|discriminate]. Qed.
Lemma image_witnesses d v : RootHeader.sized ctx -> held d=Some v -> RootImage.witnesses seal ctx size d even old tip.
Proof. intros C;unfold held;destruct (RootImage.read _ _ _ _ _) as [q|] eqn:R;try discriminate;intro V.
 apply TakeoverReceipt.held_mirrors in V as [P T];exact (RootImage.read_mirrors _ _ _ _ _ _ _ _ C R P T). Qed.
Lemma graph d v : VolumeCut.version old<VolumeCut.version tip -> held d=Some v ->
 RootCatalog.load hash d size ctx roots=Some (SelectedFile.entries v) /\ Frontier.read_root hash d ctx size roots=Some cursor /\
 forall row,List.In row (SelectedFile.entries v) -> exists ps,PoolTrace.entry hash d ctx size rows (SelectedFile.revision tip) row=Some ps.
Proof. intros G;unfold held;destruct (RootImage.read _ _ _ _ _) as [[p b x y]|] eqn:R;try discriminate.
 cbn [RootImage.p RootImage.b RootImage.x RootImage.y];intro H.
 eapply (TakeoverReceipt.owner_graph hash d ctx size rows eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y old roots digest cursor _ G).
 unfold TakeoverReceipt.owner;now rewrite H. Qed.
Variable accept:Frame.disk->list Catalog.envelope->bool.
Definition run live after := HeldBarrier.run NotOwner (fun dv=>stamp (SelectedFile.source (snd dv))) live
 (match after with None=>inl Sync|Some d=>inr d end)
 (fun d=>match held d with None=>inl Graph|Some v=>inr (d,v) end)
 (fun dv=>if accept (fst dv) (SelectedFile.entries (snd dv)) then inr tt else inl Target).
Theorem exact live after s : run live after=(inr s,true) <-> live=true /\ s=stamp tip /\ exists d v,
 after=Some d /\ held d=Some v /\ accept d (SelectedFile.entries v)=true.
Proof. unfold run;rewrite HeldBarrier.receipt_exact;split.
 - intros (->&d&v&A&R&T&S);destruct after as [disk|];try discriminate;injection A as ->.
   destruct (held d) as [u|] eqn:H;try discriminate;injection R as <-;cbn in T,S.
   destruct (accept _ _) eqn:C;try discriminate;rewrite (source _ _ H) in S.
   split;auto;split;auto;exists d,u;auto.
 - intros (->&->&d&v&->&H&C);split;[reflexivity|exists d,(d,v);rewrite H;cbn;rewrite C];repeat split;auto.
   now rewrite (source _ _ H).
Qed.
Theorem wrong_digest live after g other : other<>RootCatalog.stamp tip -> run live after<>(inr (g,other),true).
Proof. intros Ne R;apply exact in R as (_&E&_);unfold stamp in E;congruence. Qed.
(* A cached receipt for the expected root is not an alternative when the
   observed pair is internally consistent but belongs to another history. *)
Theorem other_history live d q other : RootImage.read seal ctx size d even=Some q ->
 TakeoverReceipt.mirror (RootImage.x q) (RootImage.y q)=Some other -> RootCatalog.stamp other<>digest ->
 forall s,run live (Some d)<>(inr s,true).
Proof. intros Q M Ne s R;apply exact in R as (_&_&disk&v&[= <-]&H&_);unfold held in H;rewrite Q in H.
 apply TakeoverReceipt.held_mirrors in H as [_ T];rewrite M in T;injection T as ->;apply Ne;reflexivity. Qed.
End Medium.
