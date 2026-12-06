(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require HandleSession NamespaceBarrier.
Import ListNotations.
(* The index key and the handle stored there are independent inputs.  The
   kernel inode number by itself is not a storage handle. *)
Definition pair_guard {A} (both:A->A->A) (dataset inode:A) := both dataset inode.
Section Attachment.
Context {Tag:Type}.
Record handle := H { dataset:list N; inode:N; token:@HandleSession.token Tag }.
Variables (id:list N) (n:N) (slots:N->option handle).
Definition scope h := pair_guard andb (if list_eq_dec N.eq_dec (dataset h) id then true else false) (inode h=?n)%N.
Lemma scope_exact h : scope h=true <-> dataset h=id /\ inode h=n.
Proof. unfold scope,pair_guard;rewrite andb_true_iff,N.eqb_eq;destruct (list_eq_dec _ _ _);intuition congruence. Qed.
Inductive route := NoWriter | Missing | BadIndex | Inspect (h:handle).
Definition admit active := if active:bool then match slots n with
 |Some h=>if scope h then Inspect h else BadIndex |None=>Missing end else NoWriter.
Lemma inspect_exact active h : admit active=Inspect h <-> active=true /\ slots n=Some h /\ dataset h=id /\ inode h=n.
Proof.
 split.
 - destruct active;cbn [admit];try discriminate;destruct (slots n) as [v|];try discriminate.
   destruct (scope v) eqn:S;try discriminate;intros [= <-];apply scope_exact in S;tauto.
 - intros [-> [S [D I]]];cbn [admit];rewrite S.
   assert (scope h=true) as A by (apply scope_exact;auto);now rewrite A.
Qed.
Theorem wrong_index h : slots n=Some h -> (dataset h<>id \/ inode h<>n) -> admit true=BadIndex.
Proof. intros S Bad;cbn [admit];rewrite S;destruct (scope h) eqn:D;auto;apply scope_exact in D;tauto. Qed.
(* An absent request key is not evidence that the writer is bad. An occupied
   slot describing another file is an internal inconsistency, not ENOENT. *)
Definition writer_after r := match r with NoWriter|BadIndex=>false|_=>true end.
Theorem bad_index_fences h : slots n=Some h -> (dataset h<>id \/ inode h<>n) ->
 admit (writer_after (admit true))=NoWriter.
Proof. intros S Bad;rewrite (wrong_index h S Bad);reflexivity. Qed.
Theorem missing_preserves : slots n=None -> admit true=Missing /\ writer_after (admit true)=true.
Proof. intro S;cbn [admit];rewrite S;auto. Qed.
Record pin := P { root_bytes:list N; cached:CrashFileView.view }.
Context {Store:Type}.
Variables (tag:Tag) (eqt:forall x y:Tag,{x=y}+{x<>y}) (store:Store) (get:Store->nat->option pin).
(* Inspect has no remove effect. Its selector is the same one as close; the
   remove argument is unused for Inspect. *)
Definition fetch h := fst (HandleSession.run eqt get (fun s i=>(get s i,s)) tag (token h) HandleSession.Inspect store).
Definition admitted active := match admit active with Inspect h=>option_map (fun v=>(h,v)) (fetch h)|_=>None end.
Theorem selected active h v : admitted active=Some(h,v) -> active=true /\ slots n=Some h /\ dataset h=id /\ inode h=n /\ HandleSession.allocation (token h)=tag /\ get store (HandleSession.serial (token h))=Some v.
Proof. unfold admitted;destruct (admit active) as [ | | |o] eqn:A;try discriminate;apply inspect_exact in A;unfold fetch,HandleSession.run;destruct (eqt _ _) as [T|];cbn;try discriminate;destruct (get _ _) eqn:E;intros [= <- <-];tauto. Qed.
Theorem stale_token epoch weak h : HandleSession.sessions epoch tag weak -> In (token h) weak -> HandleSession.birth (token h)<>epoch -> slots n=Some h -> forall active,admitted active=None.
Proof. intros Hist Has Old S active;destruct (admitted active) as [[q v]|] eqn:A;auto;apply selected in A as (_&Q&_&_&T&_);assert (q=h) by congruence;subst q;apply (HandleSession.token_identity _ _ _ Hist _ Has) in T;tauto. Qed.
Variables (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y})
 (rows:N->list(list N)->list(list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation revision := (RootHeader.generation (RootCatalog.head tip)).
Definition edge d i v := CrashFileView.E d i revision (root_bytes v).
Local Abbreviation sync d := (NamespaceBarrier.barrier hash ctx size eqv rows eqp eqk eqc links even p b x y old roots stamp cursor d).
(* Use the handle's dataset and inode just as LocalPool.sync_file does. Only
   the conclusion may substitute the caller's coordinates. No name needed. *)
Definition reply active after := match admitted active with Some(h,v)=>sync (dataset h) after (NamespaceBarrier.Pinned (edge (dataset h) (inode h) v) (cached v))|None=>None end.
Theorem acknowledged epoch weak active after g : HandleSession.sessions epoch tag weak -> (forall h,slots n=Some h -> In (token h) weak) ->
 VolumeCut.version old<VolumeCut.version tip -> reply active after=Some g -> exists h v d es row,
 active=true /\ slots n=Some h /\ dataset h=id /\ inode h=n /\ HandleSession.birth (token h)=epoch /\ get store (HandleSession.serial (token h))=Some v /\
 after=Some d /\ g=VolumeCut.version tip /\ TakeoverReceipt.mirror p b=Some old /\ TakeoverReceipt.mirror x y=Some tip /\
 RootCatalog.load hash d size ctx roots=Some es /\ Frontier.read_root hash d ctx size roots=Some cursor /\ Catalog.lookup id es=Some row /\ Catalog.tag row=PoolTrace.code PoolTrace.Filesystem /\ CrashFileView.open_view hash (RootCatalog.who ctx) size d (edge id n v)=Some(cached v).
Proof. intros Hist InSlots G;unfold reply;destruct (admitted active) as [[h v]|] eqn:E;try discriminate.
 apply selected in E as (W&S&D&I&T&V);apply (HandleSession.token_identity _ _ _ Hist _ (InSlots h S)) in T.
 rewrite D,I;intro R;eapply NamespaceBarrier.recovered_barrier in R;[|exact G].
 destruct R as (d&es&row&A&B&P1&P2&L&F&C&K&_&View);exists h,v,d,es,row;repeat split;auto. Qed.
End Attachment.
