// struct inflate_state is about 80 KB with its tables; it is only passed by pointer. The fields used come first:
// next_out, avail_out, total_out, next_in, read_in, avail_in, read_in_length.
#[repr(C)]
struct Head {
    next_out: *mut u8,
    avail_out: u32,
    total_out: u32,
    next_in: *const u8,
    read_in: u64,
    avail_in: u32,
    read_in_length: i32,
}
extern "C" {
    fn isal_inflate_init(state: *mut u8);
    fn isal_inflate_stateless(state: *mut u8) -> i32;
}
pub struct State(Vec<u64>);
impl State {
    pub fn new() -> State { State(vec![0u64; (1 << 20) / 8]) }
    pub fn inflate(&mut self, input: &[u8], out: &mut [u8]) -> usize {
        let p = self.0.as_mut_ptr() as *mut u8;
        unsafe {
            isal_inflate_init(p);
            let h = p as *mut Head;
            (*h).next_in = input.as_ptr();
            (*h).avail_in = input.len() as u32;
            (*h).next_out = out.as_mut_ptr();
            (*h).avail_out = out.len() as u32;
            let r = isal_inflate_stateless(p);
            if r != 0 { return 0; }
            (*h).total_out as usize
        }
    }
}
