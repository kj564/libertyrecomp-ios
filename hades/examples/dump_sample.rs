fn main() {
    let bytes = hades::dex::sample_dex_bytes();
    std::fs::write("/tmp/sample.apk", hades::apk::sample_apk_bytes()).unwrap();
    std::fs::write("/tmp/classes.dex", &bytes).unwrap();
    let dex = hades::dex::DexFile::parse(&bytes).unwrap();
    println!("{}", dex.summary());
    for c in &dex.classes {
        for m in &c.direct_methods {
            let mid = &dex.methods[m.method_idx as usize];
            let code = dex.code_item(m.code_off).unwrap();
            println!("{} code_off={} regs={} ins={} insns={:04x?}", mid.display(), m.code_off, code.registers_size, code.ins_size, code.insns);
        }
    }
    let mut i = hades::dex::Interpreter::new(&dex);
    println!("add={:?}", i.invoke_ints("LCalculator;", "add", "(II)I", &[20, 22]));
    println!("compute={:?}", i.invoke_ints("LCalculator;", "compute", "()I", &[]));
    println!("sumTo={:?}", i.invoke_ints("LCalculator;", "sumTo", "(I)I", &[10]));
}
