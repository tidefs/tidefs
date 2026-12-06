(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require FileEditScope FileEditBytes FileEditAllocation FileEditReceipt FileEditAdmission.
Import ListNotations.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id:list N) (n:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}).
Local Abbreviation select := (fun r=>FileEditAdmission.select hash disk size ctx r id n).
Local Abbreviation view := (CrashFileView.open_view hash (RootCatalog.who ctx) size disk).
Definition bind r p v := match select r with Some e=>FileEditReceipt.observed hash disk ctx size eqp eqv p v e|_=>false end.
Lemma bound_file r p v : bind r p v=true <-> exists e k ref,select r=Some e /\ CrashFileView.root_ref e=Some(k,ref) /\ FilesystemTrace.root e k ref=p /\ view e=Some v.
Proof. unfold bind;destruct (select r) as [e|];[rewrite FileEditReceipt.observed_exact|];split;try discriminate;[intros [(k&ref&A&B) V];exists e,k,ref;auto|intros (?&k&ref&[= <-]&A&B&V);eauto|intros (?&?&?&E&_);discriminate]. Qed.
Variables (old tip:RootCatalog.record) (p q:FilesystemTrace.placement) (src dst:CrashFileView.view).
Definition preview len at_ op := FileEditScope.check hash disk ctx size id n (RootCatalog.roots old) (RootCatalog.roots tip) &&
 bind old p src && bind tip q dst && FileEditBytes.check hash disk ctx size id n old tip len at_ op && FileEditAllocation.check hash disk ctx size id n old tip len at_ op.
(* The candidate has no durable label. Every observation here is derived from
   the two RootSets; neither the choice of a candidate stamp nor the cache
   supplies its selected inode. *)
Theorem roots_only other len at_ op : RootCatalog.roots tip=RootCatalog.roots other ->
 (FileEditAdmission.select hash disk size ctx tip id n=FileEditAdmission.select hash disk size ctx other id n /\ FileEditBytes.image hash disk ctx size id n tip=FileEditBytes.image hash disk ctx size id n other /\ FileEditAllocation.inode hash disk ctx size id n tip=FileEditAllocation.inode hash disk ctx size id n other) /\
 (preview len at_ op=true -> FileEditBytes.check hash disk ctx size id n old other len at_ op=true /\ FileEditAllocation.check hash disk ctx size id n old other len at_ op=true).
Proof. intro R;assert(S:select tip=select other) by (unfold FileEditAdmission.select,SelectedFile.revision;now rewrite R);assert(B:FileEditBytes.image hash disk ctx size id n tip=FileEditBytes.image hash disk ctx size id n other) by (unfold FileEditBytes.image;now rewrite S);assert(A:FileEditAllocation.inode hash disk ctx size id n tip=FileEditAllocation.inode hash disk ctx size id n other) by (unfold FileEditAllocation.inode;now rewrite S);split;[auto|unfold preview;rewrite !andb_true_iff;intros [[_ E] F];unfold FileEditBytes.check in *;unfold FileEditAllocation.check in *;now rewrite <-B,<-A]. Qed.
Inductive event := WriteLabels.
Definition effects len at_ op := if preview len at_ op then [WriteLabels] else [].
(* The effect is gated by reads from the staged roots, not an assertion
   about the writer cache. In particular a valid target alone cannot permit
   publication if any other inode, directory or peer row has changed. *)
Lemma labels_require_scope len at_ op : In WriteLabels (effects len at_ op) -> FileEditScope.check hash disk ctx size id n (RootCatalog.roots old) (RootCatalog.roots tip)=true.
Proof. unfold effects;destruct (preview _ _ _) eqn:P;[intros _|intros []]. unfold preview in P;repeat rewrite andb_true_iff in P;tauto. Qed.
Theorem collateral_no_labels len at_ op :
 (FileEditScope.check hash disk ctx size id n (RootCatalog.roots old) (RootCatalog.roots tip)=false \/
  exists oldcat newcat peer,RootCatalog.load hash disk size ctx (RootCatalog.roots old)=Some oldcat /\ RootCatalog.load hash disk size ctx (RootCatalog.roots tip)=Some newcat /\ peer<>id /\ Catalog.lookup peer oldcat<>Catalog.lookup peer newcat) -> ~In WriteLabels (effects len at_ op).
Proof. intros Bad L;apply labels_require_scope in L;destruct Bad as [B|(a&b&k&A&B&N&Diff)];[congruence|]. apply Diff;eapply FileEditScope.other_datasets;eassumption. Qed.
Theorem labels_require_edit len at_ op : In WriteLabels (effects len at_ op) -> exists e f bytes,select old=Some e /\ select tip=Some f /\ view e=Some src /\ view f=Some dst /\ FileEditBytes.whole hash disk ctx size e=Some bytes /\ FileEditAllocation.layout dst=FileEditAllocation.expected (FileEditAllocation.layout src) FileMapWire.max len at_ op /\ forall off count,CrashFileView.observe hash (RootCatalog.who ctx) size disk f off count=Some(SparseRead.slice off count (FileEditBytes.want bytes len at_ op)).
Proof. unfold effects;destruct (preview _ _ _) eqn:P;[intros _|intros []]. unfold preview in P;repeat rewrite andb_true_iff in P;destruct P as [[[[_ A] B] C] D];apply bound_file in A as (e&k&r&S&_&_&V);apply bound_file in B as (f&l&t&T&_&_&U);apply FileEditBytes.read_after_edit in C as (e'&f'&bs&S'&T'&W&_&All&_);apply FileEditAllocation.recovered_allocation in D as (a&b&I&J&E);unfold FileEditAllocation.inode in I,J;rewrite S,V in I;rewrite T,U in J;injection I as <-;injection J as <-;assert (e'=e) by congruence;assert (f'=f) by congruence;subst e' f';exists e,f,bs;repeat split;auto;intros;apply All. Qed.
Theorem invalid_file_no_labels len at_ op : (FileEditBytes.image hash disk ctx size id n old=None \/ FileEditBytes.image hash disk ctx size id n tip=None \/ (exists a b,FileEditBytes.image hash disk ctx size id n old=Some a /\ FileEditBytes.image hash disk ctx size id n tip=Some b /\ b<>FileEditBytes.want a len at_ op) \/ FileEditAllocation.layout dst<>FileEditAllocation.expected (FileEditAllocation.layout src) FileMapWire.max len at_ op) -> effects len at_ op=[].
Proof. intro Bad;destruct (effects _ _ _) as [|x xs] eqn:E;auto. assert (L:In WriteLabels (effects len at_ op)) by (unfold effects in *;destruct (preview _ _ _);cbn;congruence || auto). pose proof (labels_require_edit _ _ _ L) as (e&f&bs&S&T&V&U&W&M&All);unfold effects in E;destruct (preview _ _ _) eqn:P;try discriminate;unfold preview in P;repeat rewrite andb_true_iff in P;destruct P as [[_ C] _];apply FileEditBytes.checked_images in C as (a&A&_&B);destruct Bad as [H|[H|[(s&t&F&G&H)|H]]];congruence. Qed.
End Medium.
