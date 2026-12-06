(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool.
Require ReadOnlyInode DirectoryObservation HardLink.
Import ListNotations.
Inductive decision := Integrity | Missing | Occupied (other:N) | Full | Stage.
(* The ordered list is consumed both by the interpreter and by EmitHardLink.
   Physical reads can fail in each guard. Semantic refusals do not fence. *)
Inductive guard := CheckSource | CheckDestination | CheckCapacity | CheckOperand.
Definition schedule := [CheckSource; CheckDestination; CheckCapacity; CheckOperand].
Fixpoint execute (observe:guard->option decision) gs := match gs with
 | [] => (Stage,[]) | g::rest=>match observe g with
   | Some answer=>(answer,[g]) | None=>let '(answer,visited):=execute observe rest in (answer,g::visited) end end.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id name:list N) (n:N) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots)
 (stamp:RootHeader.octets) (cached:list FileBirth.binding) (limit:nat)
 (slot:option (FilesystemTrace.placement * CrashFileView.view))
 (eqp:forall a b:FilesystemTrace.placement,{a=b}+{a<>b})
 (eqv:forall a b:CrashFileView.view,{a=b}+{a<>b}).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation names := (DirectoryObservation.read_names hash disk ctx size id links even p b x y old roots stamp cached).
Local Abbreviation row f := (FileEditScope.find_inode n (FileBirth.ir f)).
Local Abbreviation edge f r := (NamespacePath.edge id (Row.revision (FileBirth.tab f)) r).
Local Abbreviation dest ns := (DirectoryObservation.answer name ns).
Local Abbreviation observes := (FileEditReceipt.observed hash disk ctx size eqp eqv).
Local Abbreviation whole := (FileEditBytes.whole hash disk ctx size).
(* Outer None is a damaged/mismatched row, inner None means both sources checked absent. *)
Definition source f : option (option (CrashFileView.edge * FilesystemTrace.placement * CrashFileView.view)) :=
 match row f,slot with | None,None=>Some None |Some r,Some(place,file)=>let e:=edge f r in
 match ReadOnlyInode.place e with Some actual=>if eqp actual place then Some(Some(e,place,file)) else None |None=>None end |_,_=>None end.
Definition readable e place file := observes place file e && match whole e with Some _=>true|None=>false end.
Definition consider ns f := match source f with None=>Integrity |Some None=>Missing |Some(Some(e,place,file))=>match dest ns with Some k=>Occupied k |None=>if limit <=? length ns then Full else if readable e place file then Stage else Integrity end end.
Definition review := match names,part with Some ns,Some f=>consider ns f |_,_=>Integrity end.
Lemma missing_source f : source f=Some None <-> row f=None /\ slot=None.
Proof. unfold source;destruct (row f) as [r|],slot as [[place file]|];try destruct (ReadOnlyInode.place _) as [actual|];try destruct (eqp actual place);intuition discriminate. Qed.
Lemma live_source f e place file : source f=Some(Some(e,place,file)) -> exists r,row f=Some r /\ e=edge f r /\ ReadOnlyInode.place e=Some place /\ slot=Some(place,file).
Proof. unfold source;destruct (row f) as [r|] eqn:R,slot as [[p0 f0]|];try discriminate;destruct (ReadOnlyInode.place _) as [actual|] eqn:P;try discriminate;destruct (eqp actual p0);try discriminate;intros [= <- <- <-];subst;exists r;repeat split;auto. Qed.
Lemma ready f ns : VolumeCut.version old<VolumeCut.version tip -> names=Some ns -> part=Some f -> cached=ns /\ ns=DirectoryObservation.bindings f /\ dest ns=option_map CrashFileView.inode (FileBirth.lookup id name f).
Proof. intros G N F;apply (DirectoryObservation.listed _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in N as (_&_&_&C&g&F'&B&A);rewrite F in F';injection F' as <-;auto. Qed.
Lemma has_alias f r : part=Some f -> row f=Some r -> exists d,In d (FileBirth.ds f) /\ NamespacePath.birth d=n.
Proof. intros F R;apply PinObservation.linked_names,LinkedRows.linked_exact in F as (_&_&A);apply find_some in R as (I&K);apply N.eqb_eq in K;destruct (A r I) as (d&D&E);exists d;split;congruence. Qed.
Theorem missing_exact : review=Missing <-> exists ns f,names=Some ns /\ part=Some f /\ row f=None /\ slot=None.
Proof. unfold review,consider;destruct names as [ns|],part as [f|];try (split;[discriminate|intros (?&?&N&F&_);discriminate]);split.
 - destruct (source f) as [[[[e place] file]|]|] eqn:S;try discriminate;[destruct (dest ns);try discriminate;destruct (limit <=? _);try discriminate;destruct (readable _ _ _);discriminate|];intros _;apply missing_source in S;exists ns,f;auto.
 - intros (a&b0&[= <-]&[= <-]&R&K);rewrite (proj2 (missing_source f) (conj R K));reflexivity. Qed.
Theorem absent_even_if_occupied ns f k : names=Some ns -> part=Some f -> row f=None -> slot=None -> dest ns=Some k -> review=Missing.
Proof. intros;apply missing_exact;eauto 8. Qed.
Theorem absent_has_no_alias : review=Missing -> exists f,part=Some f /\ forall d,In d (FileBirth.ds f) -> NamespacePath.birth d<>n.
Proof. intros R;apply missing_exact in R as (_&f&_&F&K&_);exists f;split;auto;eapply PinObservation.detached_has_no_name;eauto. Qed.
Theorem occupied_exact k : review=Occupied k -> exists ns f e place file,names=Some ns /\ part=Some f /\ source f=Some(Some(e,place,file)) /\ dest ns=Some k.
Proof. unfold review,consider;destruct names as [ns|] eqn:N,part as [f|] eqn:F;try discriminate;destruct (source f) as [[[[e place] file]|]|] eqn:S;try discriminate;destruct (dest ns) as [j|] eqn:D;[intros [= <-];eauto 9|destruct (limit <=? _);try discriminate;destruct (readable _ _ _);discriminate]. Qed.
Theorem occupied_published k : VolumeCut.version old<VolumeCut.version tip -> review=Occupied k -> exists f d t,part=Some f /\ In d (FileBirth.ds f) /\ NamespacePath.birth d=n /\ FileBirth.lookup id name f=Some t /\ CrashFileView.inode t=k.
Proof. intros G R;apply occupied_exact in R as (ns&f&e&place&file&N&F&S&D);apply live_source in S as (r&R&_);destruct (has_alias _ _ F R) as (d&I&K);pose proof (ready _ _ G N F) as (_&_&E);rewrite D in E;destruct (FileBirth.lookup id name f) as [t|] eqn:Target;try discriminate;cbn in E;injection E as Kt;exists f,d,t;repeat split;auto. Qed.
Theorem full_checked : review=Full -> exists ns f e place file,names=Some ns /\ part=Some f /\ source f=Some(Some(e,place,file)) /\ dest ns=None /\ limit<=length ns.
Proof. unfold review,consider;destruct names as [ns|],part as [f|];try discriminate;destruct (source f) as [[[[e place] file]|]|] eqn:S;try discriminate;destruct (dest ns) eqn:D;try discriminate;destruct (limit <=? length ns) eqn:L;[intros _;apply Nat.leb_le in L;exists ns,f,e,place,file;repeat split;auto|destruct (readable _ _ _);discriminate]. Qed.
Theorem staging_checked : review=Stage -> exists ns f e place file bytes,names=Some ns /\ part=Some f /\ source f=Some(Some(e,place,file)) /\ dest ns=None /\ length ns<limit /\ observes place file e=true /\ whole e=Some bytes.
Proof. unfold review,consider,readable;destruct names as [ns|],part as [f|];try discriminate;destruct (source f) as [[[[e place] file]|]|] eqn:S;try discriminate;destruct (dest ns) eqn:D;try discriminate;destruct (limit <=? length ns) eqn:L;try discriminate;apply Nat.leb_gt in L;destruct (observes place file e) eqn:O;cbn;try discriminate;destruct (whole e) as [bytes|] eqn:B;try discriminate;intros _;exists ns,f,e,place,file,bytes;repeat split;auto. Qed.
Theorem unreadable_table : part=None -> review=Integrity.
Proof. unfold review;intros F;rewrite F;destruct names;reflexivity. Qed.
Definition observe ns f g := match g with
 | CheckSource=>match source f with None=>Some Integrity |Some None=>Some Missing |Some(Some _)=>None end
 | CheckDestination=>option_map Occupied (dest ns)
 | CheckCapacity=>if limit <=? length ns then Some Full else None
 | CheckOperand=>match source f with Some(Some(e,p,v))=>if readable e p v then None else Some Integrity | _=>Some Integrity end end.
Theorem schedule_refines ns f : fst(execute (observe ns f) schedule)=consider ns f.
Proof. unfold schedule,consider;cbn [execute observe];destruct (source f) as [[[ [e p0] v]|]|];cbn;auto;
 destruct (dest ns), (limit<=?length ns), (readable e p0 v);reflexivity. Qed.
Theorem measured_refusals ns f : (source f=Some None -> execute (observe ns f) schedule=(Missing,[CheckSource])) /\
 (forall e p v k,source f=Some(Some(e,p,v)) -> dest ns=Some k -> execute (observe ns f) schedule=(Occupied k,[CheckSource;CheckDestination])) /\
 (forall e p v,source f=Some(Some(e,p,v)) -> dest ns=None -> limit<=length ns -> execute (observe ns f) schedule=(Full,[CheckSource;CheckDestination;CheckCapacity])).
Proof. split;[intro S;unfold schedule;cbn [execute observe];now rewrite S|split].
 - intros e p0 v k S K;unfold schedule;cbn [execute observe];now rewrite S,K.
 - intros e p0 v S K B;unfold schedule;cbn [execute observe];now rewrite S,K,(proj2 (Nat.leb_le _ _) B). Qed.
End Medium.
