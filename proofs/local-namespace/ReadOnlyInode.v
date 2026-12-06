(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require ReadOnlyDirectory FileEditAllocation.
Import ListNotations.

(* Only a verified table and an empty cache slot can establish ENOENT. *)
Inductive route := Missing | Compare | Reject.
Definition choose disk_row cached := match disk_row,cached with
 | true,true => Compare | false,false => Missing | _,_ => Reject end.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id:list N) (n:N) (snap:ReadOnlyDirectory.snapshot).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id (ReadOnlyDirectory.root snap)).
Local Abbreviation row f := (FileEditScope.find_inode n (FileBirth.ir f)).
Local Abbreviation edge f r := (NamespacePath.edge id (Row.revision (FileBirth.tab f)) r).
Local Abbreviation bindings := DirectoryObservation.bindings.
Definition aliases f := length (filter (fun b:FileBirth.binding => (snd b =? n)%N) (bindings f)).
Definition place e := match CrashFileView.root_ref e with
 | Some(k,r)=>Some(FilesystemTrace.root e k r) | None=>None end.
(* Keep failure outside the option denoting an absent row. Do not retry at another root. *)
Definition locate := match part with None=>None | Some f=>
 if list_eq_dec FileBirth.eqbind (ReadOnlyDirectory.names snap) (bindings f) then
 match row f with None=>Some None | Some r=>let e:=edge f r in
 match place e with Some p=>Some(Some(e,p,aliases f))|None=>None end end else None end.
Lemma missing : locate=Some None <-> exists f,part=Some f /\ bindings f=ReadOnlyDirectory.names snap /\ row f=None.
Proof. unfold locate;destruct part as [f|];[destruct (list_eq_dec _ _ _)|];try (split;[discriminate|intros (?&?&?&?);congruence]).
 destruct (row f) as [r|] eqn:R;[destruct (place _) |];split;try discriminate;try (intros (g&[= <-]&_&H);congruence);eauto. Qed.
Lemma present e p links : locate=Some(Some(e,p,links)) -> exists f r,part=Some f /\ row f=Some r /\ e=edge f r /\ place e=Some p /\ links=aliases f /\ bindings f=ReadOnlyDirectory.names snap /\ CrashFileView.inode e=n.
Proof. unfold locate;destruct part as [f|];try discriminate;destruct (list_eq_dec _ _ _);try discriminate;destruct (row f) as [r|] eqn:R;try discriminate;destruct (place _) eqn:P;try discriminate;intros [= <- <- <-]. exists f,r;repeat split;auto. apply find_some in R as [_ H];now apply N.eqb_eq in H. Qed.
Lemma no_alias_if_missing : locate=Some None -> forall d, In d (ReadOnlyDirectory.names snap) -> snd d<>n.
Proof. intros M d I;apply missing in M as (f&F&B&R);rewrite <-B in I;apply in_map_iff in I as (raw&<-&I).
 apply ReadOnlyDirectory.linked,LinkedRows.linked_exact in F as (_&All&_);destruct (All _ I) as (r&(InR&K)&_);intro H;cbn [snd] in H;apply find_none with (x:=r) in R;auto;change ((NamespacePath.ino r=?n)%N=false) in R;rewrite K,H,N.eqb_refl in R;discriminate. Qed.
Local Abbreviation m := (RootCatalog.who ctx).
(* For direct files the authenticated inode row contains length and allocation.
   Metadata queries do not read payload bytes. Indirect files require the map. *)
Definition layout e := match CrashFileView.root_ref e with
 | Some(Frame.Data,r)=>Some(CrashFileView.Direct r)
 | Some(Frame.Metadata,_)=>CrashFileView.descriptor hash m size disk e | _=>None end.
Variables (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}).
Definition verified (p:FilesystemTrace.placement) (v:CrashFileView.view) := match locate with
 | Some(Some(e,actual,links))=>if eqp actual p then match layout e with
 | Some w=>if eqv w v then Some links else None | None=>None end else None | _=>None end.
Theorem verified_exact p v links : verified p v=Some links <-> exists e,locate=Some(Some(e,p,links)) /\ layout e=Some v.
Proof. unfold verified;destruct locate as [[[[e a] l]|]|] eqn:L;try (split;[discriminate|intros (?&?&_);discriminate]).
 destruct (eqp a p), (layout e) as [w|] eqn:W;try destruct (eqv w v);split;try discriminate;try (intros (b&H&K);injection H as <-;congruence);intros [= <-];subst;eauto. Qed.
(* The carrier dispatches on the presence bits, never the truthiness of a
   failed read. A cache entry by itself cannot authorize Compare. *)
Definition has {A} (x:option A) := match x with Some _=>true|None=>false end.
Definition dispatch (cached:option (FilesystemTrace.placement*CrashFileView.view)) :=
 match locate with None=>None | Some disk_row=>match choose (has disk_row) (has cached) with
 | Missing=>Some None | Compare=>match cached with Some(p,v)=>option_map (@Some nat) (verified p v)|None=>None end
 | Reject=>None end end.
Theorem dispatch_absent cache : dispatch cache=Some None <-> locate=Some None /\ cache=None.
Proof. unfold dispatch;destruct locate as [[item|]|],cache as [[p v]|];cbn [has choose];try destruct (verified p v);cbn [option_map];intuition congruence. Qed.
Theorem dispatch_ready cache links : dispatch cache=Some(Some links) <-> exists p v,cache=Some(p,v) /\ verified p v=Some links.
Proof.
 destruct cache as [[p v]|].
 - assert (H: (exists a b, Some(p,v)=Some(a,b) /\ verified a b=Some links) <-> verified p v=Some links).
   { split;[intros (a&b&[= <- <-]&K);exact K|eauto]. }
   rewrite H;unfold dispatch;destruct locate as [[item|]|] eqn:L;cbn [has choose];
   try (unfold verified;rewrite L;intuition discriminate).
   destruct (verified p v);cbn;intuition congruence.
 - unfold dispatch;destruct locate as [[item|]|];cbn [has choose];split;try discriminate;intros (?&?&H&_);discriminate.
 Qed.
Definition info p v := option_map (fun links=>(CrashFileView.eof v,links,FileEditAllocation.frames (FileEditAllocation.layout v))) (verified p v).
Theorem stat_bound p v a : info p v=Some a -> exists f r,part=Some f /\ row f=Some r /\ place (edge f r)=Some p /\ layout (edge f r)=Some v /\ a=(CrashFileView.eof v,aliases f,FileEditAllocation.frames (FileEditAllocation.layout v)).
Proof. unfold info;destruct (verified p v) eqn:V;try discriminate;intros [= <-];apply verified_exact in V as (e&L&M);apply present in L as (f&r&F&R&->&P&->&_);eauto 8. Qed.
Definition read p v off count := match verified p v with None=>None |Some _=>RecoveredRead.clipped hash disk m size id n (CrashFileView.chunks v) (CrashFileView.eof v) off count end.
Theorem read_bound p v off count out : read p v off count=Some out -> (exists e links,locate=Some(Some(e,p,links)) /\ layout e=Some v) /\ SparseRead.collect (SparseRead.slice off (RecoveredRead.window (CrashFileView.eof v) off count) (flat_map (RecoveredRead.logical_bytes hash disk m size id n) (CrashFileView.chunks v)))=Some out.
Proof. unfold read;destruct (verified _ _) eqn:V;try discriminate;intro R;split;[apply verified_exact in V as (e&L&M);eauto|unfold RecoveredRead.clipped in R;now rewrite RecoveredRead.range_exact in R]. Qed.
Definition seek p v off want := option_map (fun _=>SparseSeek.seek want off (map LiveFileMap.run (CrashFileView.chunks v))) (verified p v).
Theorem seek_bound p v off want answer : seek p v off want=Some answer -> (exists e links,locate=Some(Some(e,p,links)) /\ layout e=Some v) /\ SparseSeek.answer (SparseSeek.eligible want off (map LiveFileMap.run (CrashFileView.chunks v))) answer.
Proof. unfold seek;destruct (verified _ _) eqn:V;try discriminate;intros [= <-];split;[apply verified_exact in V as (e&L&M);eauto|apply SparseSeek.seek_is_first]. Qed.
End Medium.
